//! INVARIANT: Credential-free mailbox operations. Requests name an engine-owned
//! account, never an endpoint or authentication material. Sending stays on the
//! draft confirmation flow and is deliberately absent here.
use super::*;
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};
use serde_json::{json, Value};

const MAX_PAGE: u32 = 100;
const MAX_MESSAGE_BYTES: usize = 25 * 1024 * 1024;
const SUMMARY_BYTES: usize = 64 * 1024;
type Session = async_imap::Session<ImapStream>;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxRequest {
    pub account: String,
    pub operation: MailboxOperation,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum MailboxMessageRef {
    Uid { uid: u32, uid_validity: u32 },
    MessageId { message_id: String },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum MailboxDestination {
    Folder { name: String },
    Archive {},
    Trash {},
    Inbox {},
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case", deny_unknown_fields)]
pub enum MailboxOperation {
    Folders {},
    Status {
        folder: String,
    },
    List {
        folder: String,
        limit: Option<u32>,
        before_uid: Option<u32>,
        uid_validity: Option<u32>,
        search: Option<String>,
    },
    Read {
        folder: String,
        message: MailboxMessageRef,
    },
    Attachment {
        folder: String,
        message: MailboxMessageRef,
        index: usize,
    },
    SetSeen {
        folder: String,
        message: MailboxMessageRef,
        seen: bool,
    },
    Move {
        folder: String,
        message: MailboxMessageRef,
        destination: MailboxDestination,
    },
}

impl MailboxOperation {
    pub fn mutates(&self) -> bool {
        matches!(self, Self::SetSeen { .. } | Self::Move { .. })
    }

    fn folder(&self) -> Option<&str> {
        match self {
            Self::Folders {} => None,
            Self::Status { folder }
            | Self::List { folder, .. }
            | Self::Read { folder, .. }
            | Self::Attachment { folder, .. }
            | Self::SetSeen { folder, .. }
            | Self::Move { folder, .. } => Some(folder),
        }
    }
}

impl MailboxRequest {
    /// INVARIANT: Never return a provider's error text. An IMAP server or token
    /// endpoint may echo authentication material in an error response.
    pub async fn execute(&self, pool: &PgPool) -> Result<Value, BoxError> {
        let account = EmailStore::get(pool, &self.account)
            .await
            .map_err(|_| "Mailbox account lookup failed")?
            .ok_or("Mailbox account is not configured")?;
        let token = crate::core::oauth::linked_account_token(pool, account.oauth_account_id)
            .await
            .map_err(|_| "Mailbox OAuth refresh failed; reconnect the account")?;
        EmailClient::mailbox(&account, &self.operation, token.as_deref()).await
    }
}

fn encode_folder(name: &str) -> String {
    let mut result = String::new();
    let mut encoded = Vec::new();
    fn flush(result: &mut String, encoded: &mut Vec<u8>) {
        if !encoded.is_empty() {
            result.push('&');
            result.push_str(&STANDARD_NO_PAD.encode(&*encoded).replace('/', ","));
            result.push('-');
            encoded.clear();
        }
    }
    for c in name.chars() {
        if (' '..='~').contains(&c) {
            flush(&mut result, &mut encoded);
            result.push(c);
            if c == '&' {
                result.push('-');
            }
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                encoded.extend_from_slice(&unit.to_be_bytes());
            }
        }
    }
    flush(&mut result, &mut encoded);
    result
}

fn decode_folder(name: &str) -> Result<String, BoxError> {
    let mut rest = name;
    let mut result = String::new();
    while let Some((plain, after)) = rest.split_once('&') {
        result.push_str(plain);
        let (encoded, remaining) = after
            .split_once('-')
            .ok_or("Malformed IMAP folder encoding")?;
        if encoded.is_empty() {
            result.push('&');
        } else {
            let bytes = STANDARD_NO_PAD.decode(encoded.replace(',', "/"))?;
            if bytes.len() % 2 != 0 {
                return Err("Malformed IMAP folder encoding".into());
            }
            let units: Vec<_> = bytes
                .chunks_exact(2)
                .map(|b| u16::from_be_bytes([b[0], b[1]]))
                .collect();
            result.push_str(&String::from_utf16(&units)?);
        }
        rest = remaining;
    }
    result.push_str(rest);
    Ok(result)
}

fn validate_folder(folder: &str) -> Result<(), BoxError> {
    if folder.is_empty() || folder.chars().any(char::is_control) {
        return Err("Mailbox folder must be nonempty and contain no control characters".into());
    }
    Ok(())
}

async fn folders(session: &mut Session) -> Result<Vec<Value>, BoxError> {
    let names: Vec<_> = session
        .list(Some(""), Some("\"*\""))
        .await
        .map_err(|_| "Mailbox folder listing failed")?
        .try_collect()
        .await
        .map_err(|_| "Mailbox folder listing failed")?;
    names
        .iter()
        .map(|n| {
            Ok(json!({
                "name": decode_folder(n.name())?, "delimiter": n.delimiter(),
                "attributes": n.attributes().iter().map(|a| format!("{a:?}")).collect::<Vec<_>>()
            }))
        })
        .collect()
}

struct Content {
    raw: Vec<u8>,
    flags: Vec<String>,
    internal_date: Option<String>,
}

async fn fetch(session: &mut Session, uid: u32, summary: bool) -> Result<Content, BoxError> {
    let bound = if summary {
        SUMMARY_BYTES
    } else {
        MAX_MESSAGE_BYTES + 1
    };
    let messages: Vec<_> = session
        .uid_fetch(
            uid.to_string(),
            format!("(UID FLAGS INTERNALDATE BODY.PEEK[]<0.{bound}>)"),
        )
        .await
        .map_err(|_| "Mailbox message fetch failed")?
        .try_collect()
        .await
        .map_err(|_| "Mailbox message fetch failed")?;
    let Some((message, body)) = messages.iter().find_map(|m| {
        (m.uid == Some(uid))
            .then(|| m.body().map(|b| (m, b)))
            .flatten()
    }) else {
        return Err(if messages.iter().any(|m| m.uid == Some(uid)) {
            "Mailbox server omitted the message body"
        } else {
            "Mailbox message no longer exists"
        }
        .into());
    };
    if body.len()
        > if summary {
            SUMMARY_BYTES
        } else {
            MAX_MESSAGE_BYTES
        }
    {
        return Err("Mailbox server response exceeds the requested fetch limit".into());
    }
    Ok(Content {
        raw: body.to_vec(),
        flags: message.flags().map(|f| format!("{f:?}")).collect(),
        internal_date: message.internal_date().map(|d| d.to_rfc3339()),
    })
}

async fn fetch_summaries(
    session: &mut Session,
    uids: &[u32],
) -> Result<Vec<(u32, Content)>, BoxError> {
    if uids.is_empty() {
        return Ok(Vec::new());
    }
    let uid_set = uids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let messages: Vec<_> = session
        .uid_fetch(
            &uid_set,
            format!("(UID FLAGS INTERNALDATE BODY.PEEK[]<0.{SUMMARY_BYTES}>)"),
        )
        .await
        .map_err(|_| "Mailbox message fetch failed")?
        .try_collect()
        .await
        .map_err(|_| "Mailbox message fetch failed")?;
    let mut fetched = std::collections::BTreeMap::new();
    let mut uids_without_body = std::collections::BTreeSet::new();
    for message in &messages {
        let Some(uid) = message.uid.filter(|u| uids.contains(u)) else {
            continue;
        };
        let Some(body) = message.body() else {
            uids_without_body.insert(uid);
            continue;
        };
        if body.len() > SUMMARY_BYTES {
            return Err("Mailbox server response exceeds the requested fetch limit".into());
        }
        fetched.insert(
            uid,
            Content {
                raw: body.to_vec(),
                flags: message.flags().map(|f| format!("{f:?}")).collect(),
                internal_date: message.internal_date().map(|d| d.to_rfc3339()),
            },
        );
    }
    if uids_without_body.iter().any(|u| !fetched.contains_key(u)) {
        return Err("Mailbox server omitted the message body".into());
    }
    Ok(fetched.into_iter().rev().collect())
}

async fn fetch_headers(
    session: &mut Session,
    uids: &[u32],
) -> Result<Vec<(u32, Vec<u8>)>, BoxError> {
    if uids.is_empty() {
        return Ok(Vec::new());
    }
    let uid_set = uids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let messages: Vec<_> = session
        .uid_fetch(
            &uid_set,
            format!("(UID BODY.PEEK[HEADER]<0.{SUMMARY_BYTES}>)"),
        )
        .await
        .map_err(|_| "Mailbox header fetch failed")?
        .try_collect()
        .await
        .map_err(|_| "Mailbox header fetch failed")?;
    let mut fetched = std::collections::BTreeMap::new();
    let mut uids_without_header = std::collections::BTreeSet::new();
    for message in &messages {
        let Some(uid) = message.uid.filter(|u| uids.contains(u)) else {
            continue;
        };
        let Some(bytes) = message.header().or_else(|| message.body()) else {
            uids_without_header.insert(uid);
            continue;
        };
        if bytes.len() > SUMMARY_BYTES {
            return Err("Mailbox server response exceeds the requested fetch limit".into());
        }
        fetched.insert(uid, bytes.to_vec());
    }
    if uids_without_header.iter().any(|u| !fetched.contains_key(u)) {
        return Err("Mailbox server omitted the message header".into());
    }
    Ok(fetched.into_iter().collect())
}

/// A message id without its angle brackets, whichever way it was written.
pub(super) fn normalized_id(id: &str) -> &str {
    id.trim().trim_start_matches('<').trim_end_matches('>')
}

async fn resolve(
    session: &mut Session,
    validity: u32,
    message: &MailboxMessageRef,
) -> Result<u32, BoxError> {
    match message {
        MailboxMessageRef::Uid { uid, uid_validity } => {
            if *uid == 0 || *uid_validity != validity {
                return Err(
                    "Mailbox UIDVALIDITY changed or UID is invalid; list the folder again".into(),
                );
            }
            // INVARIANT: STORE/MOVE can report success for a vanished UID.
            // Verify presence before reporting a mutation succeeded.
            let found = session
                .uid_search(format!("UID {uid}"))
                .await
                .map_err(|_| "Mailbox UID lookup failed")?;
            if !found.contains(uid) {
                return Err("Mailbox message no longer exists".into());
            }
            Ok(*uid)
        }
        MailboxMessageRef::MessageId { message_id } => {
            let id = normalized_id(message_id);
            if id.is_empty() || !id.is_ascii() || id.chars().any(char::is_control) {
                return Err("Mailbox Message-ID must be a nonempty ASCII header value".into());
            }
            let quoted = id.replace('\\', "\\\\").replace('"', "\\\"");
            let candidates: Vec<u32> = session
                .uid_search(format!("HEADER Message-ID \"{quoted}\""))
                .await
                .map_err(|_| "Mailbox Message-ID lookup failed")?
                .into_iter()
                .collect();
            if candidates.len() > MAX_PAGE as usize {
                return Err("Mailbox Message-ID is too ambiguous".into());
            }
            let headers = fetch_headers(session, &candidates).await?;
            let parser = mail_parser::MessageParser::default();
            let mut exact = Vec::new();
            for (uid, raw_header) in headers {
                let parsed = parser
                    .parse(&raw_header)
                    .ok_or("Mailbox message is malformed")?;
                if parsed
                    .message_id()
                    .is_some_and(|value| normalized_id(value) == id)
                {
                    exact.push(uid);
                }
            }
            match exact.as_slice() {
                [uid] => Ok(*uid),
                [] => Err("Mailbox Message-ID not found in the source folder".into()),
                _ => Err("Mailbox Message-ID is ambiguous in the source folder; use a UID and UIDVALIDITY".into()),
            }
        }
    }
}

fn message_json(raw: &[u8], uid: u32) -> Result<Value, BoxError> {
    let parsed = mail_parser::MessageParser::default()
        .parse(raw)
        .ok_or("Mailbox message is malformed")?;
    Ok(json!({
        "uid":uid, "message_id":parsed.message_id().unwrap_or(""),
        "from":format_address(parsed.from()), "to":format_address(parsed.to()), "cc":format_address(parsed.cc()),
        "subject":parsed.subject().unwrap_or(""), "date":parsed.date().map(|d| d.to_rfc3339()),
        "body": parsed.body_text(0).map(|t| t.to_string()).or_else(|| parsed.body_html(0).map(|h| strip_html_tags(&h))).unwrap_or_default(),
        "attachments":extract_attachment_info(&parsed),
    }))
}

impl EmailClient {
    pub async fn mailbox(
        account: &EmailAccount,
        operation: &MailboxOperation,
        token: Option<&str>,
    ) -> Result<Value, BoxError> {
        tokio::time::timeout(super::email_client::IMAP_OP_TIMEOUT, async {
            if let Some(folder) = operation.folder() {
                validate_folder(folder)?;
            }
            let mut session = imap_connect(account, token).await.map_err(|_| {
                "Mailbox connection or authentication failed; check the configured account"
            })?;
            let result = mailbox_session(&mut session, operation).await;
            // INVARIANT: LOGOUT never expunges. CLOSE would delete unrelated
            // mail flagged by another client and must never be used here.
            let _ = session.logout().await;
            result
        })
        .await
        .map_err(|_| {
            "Mailbox operation timed out; a mutation may have completed, reconcile before retrying"
        })?
    }
}

async fn mailbox_session(
    session: &mut Session,
    operation: &MailboxOperation,
) -> Result<Value, BoxError> {
    if matches!(operation, MailboxOperation::Folders {}) {
        return Ok(json!({"folders":folders(session).await?}));
    }
    let folder = operation
        .folder()
        .ok_or("Mailbox source folder is required")?;
    let wire_folder = encode_folder(folder);
    let mailbox = if operation.mutates() {
        session.select(&wire_folder).await
    } else {
        session.examine(&wire_folder).await
    }
    .map_err(|_| "Mailbox source folder cannot be opened")?;
    let validity = mailbox
        .uid_validity
        .ok_or("Mailbox server omitted UIDVALIDITY")?;
    let mut result = json!({"folder":folder,"uid_validity":validity});
    match operation {
        MailboxOperation::Status { .. } => {
            result["exists"] = mailbox.exists.into();
            result["uid_next"] = json!(mailbox.uid_next);
        }
        MailboxOperation::List {
            limit,
            before_uid,
            uid_validity,
            search,
            ..
        } => {
            let limit = limit.unwrap_or(20);
            if limit == 0 || limit > MAX_PAGE {
                return Err("Mailbox page limit must be between 1 and 100".into());
            }
            if before_uid.is_some() && *uid_validity != Some(validity)
                || uid_validity.is_some_and(|v| v != validity)
            {
                return Err(
                    "Mailbox pagination requires the current UIDVALIDITY; list the folder again"
                        .into(),
                );
            }
            let raw_query = search
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("UNDELETED");
            if raw_query.chars().any(char::is_control) {
                return Err("Mailbox search cannot contain control characters".into());
            }
            let non_ascii_query = (!raw_query.is_ascii()).then_some(raw_query);
            let imap_query = match non_ascii_query {
                Some(orig) => {
                    let sanitized = sanitize_search_query(orig);
                    if sanitized.trim().is_empty() || !sanitized.is_ascii() {
                        "UNDELETED".to_string()
                    } else {
                        sanitized
                    }
                }
                None => raw_query.to_string(),
            };
            let found = session.uid_search(&imap_query).await.map_err(|_| {
                "Mailbox search failed; check the search criteria and server charset support"
            })?;
            let mut uids: Vec<_> = found
                .into_iter()
                .filter(|u| before_uid.is_none_or(|b| *u < b))
                .collect();
            uids.sort_unstable_by(|a, b| b.cmp(a));
            let batch_size = if non_ascii_query.is_some() {
                (limit * 3).clamp(60, MAX_PAGE) as usize
            } else {
                limit as usize
            };
            let more_candidates = uids.len() > batch_size;
            uids.truncate(batch_size);
            let fetched = fetch_summaries(session, &uids).await?;
            let mut messages: Vec<(u32, Value)> = Vec::with_capacity(fetched.len());
            for (uid, content) in fetched {
                let mut message = message_json(&content.raw, uid)?;
                let body_text = message["body"].as_str().unwrap_or("");
                if let Some(orig) = non_ascii_query {
                    let summary = EmailSummary {
                        uid,
                        message_id: message["message_id"].as_str().unwrap_or("").to_string(),
                        from: message["from"].as_str().unwrap_or("").to_string(),
                        subject: message["subject"].as_str().unwrap_or("").to_string(),
                        date: message["date"].as_str().unwrap_or("").to_string(),
                        preview: body_text.to_string(),
                    };
                    if !matches_search_filter(&summary, orig) {
                        continue;
                    }
                }
                let preview: String = body_text.chars().take(500).collect();
                message["preview"] = preview.into();
                message
                    .as_object_mut()
                    .expect("message object")
                    .remove("body");
                message
                    .as_object_mut()
                    .expect("message object")
                    .remove("attachments");
                message["flags"] = json!(content.flags);
                messages.push((uid, message));
            }
            let next_before_uid = if messages.len() > limit as usize {
                messages.truncate(limit as usize);
                messages.last().map(|(uid, _)| *uid)
            } else if more_candidates {
                uids.last().copied()
            } else {
                None
            };
            result["messages"] = json!(messages.into_iter().map(|(_, m)| m).collect::<Vec<_>>());
            result["next_before_uid"] = json!(next_before_uid);
        }
        MailboxOperation::Read { message, .. } | MailboxOperation::Attachment { message, .. } => {
            let uid = resolve(session, validity, message).await?;
            let content = fetch(session, uid, false).await?;
            let raw = content.raw;
            if let MailboxOperation::Attachment { index, .. } = operation {
                use mail_parser::MimeHeaders;
                let parsed = mail_parser::MessageParser::default()
                    .parse(&raw)
                    .ok_or("Mailbox message is malformed")?;
                let part = parsed
                    .attachment(*index)
                    .ok_or("Mailbox attachment index not found")?;
                result["attachment"] = json!({"filename": part.attachment_name().map(str::to_owned).unwrap_or_else(|| fallback_attachment_name(part)),
                    "mime_type":mime_type_from_content_type(part.content_type()), "base64":base64::engine::general_purpose::STANDARD.encode(part.contents())});
            } else {
                result["message"] = message_json(&raw, uid)?;
                result["message"]["flags"] = json!(content.flags);
                result["message"]["internal_date"] = json!(content.internal_date);
                result["message"]["raw_base64"] =
                    json!(base64::engine::general_purpose::STANDARD.encode(&raw));
            }
        }
        MailboxOperation::SetSeen { message, seen, .. } => {
            let uid = resolve(session, validity, message).await?;
            session
                .uid_store(
                    uid.to_string(),
                    if *seen {
                        "+FLAGS.SILENT (\\Seen)"
                    } else {
                        "-FLAGS.SILENT (\\Seen)"
                    },
                )
                .await
                .map_err(|_| "Mailbox flag update failed; reconcile before retrying")?
                .try_collect::<Vec<_>>()
                .await
                .map_err(|_| "Mailbox flag update failed; reconcile before retrying")?;
            let stored = fetch(session, uid, true).await?;
            if stored.flags.iter().any(|f| f == "Seen") != *seen {
                return Err("Mailbox server did not persist the requested read flag".into());
            }
            result["uid"] = uid.into();
            result["seen"] = (*seen).into();
        }
        MailboxOperation::Move {
            message,
            destination,
            ..
        } => {
            let uid = resolve(session, validity, message).await?;
            let destination = match destination {
                MailboxDestination::Folder { name } => name.clone(),
                MailboxDestination::Inbox {} => "INBOX".into(),
                special => {
                    let attribute = if matches!(special, MailboxDestination::Archive {}) {
                        "Archive"
                    } else {
                        "Trash"
                    };
                    let choices: Vec<_> = folders(session)
                        .await?
                        .into_iter()
                        .filter(|f| {
                            f["attributes"]
                                .as_array()
                                .is_some_and(|a| a.iter().any(|v| v == attribute))
                        })
                        .collect();
                    match choices.as_slice() {
                        [choice] => choice["name"].as_str().ok_or("Mailbox folder name missing")?.to_string(),
                        _ => return Err("Mailbox special-use destination missing or ambiguous; specify an explicit destination folder".into()),
                    }
                }
            };
            validate_folder(&destination)?;
            if destination == folder
                || destination.eq_ignore_ascii_case("INBOX") && folder.eq_ignore_ascii_case("INBOX")
            {
                return Err("Mailbox source and destination folders are the same".into());
            }
            let caps = session
                .capabilities()
                .await
                .map_err(|_| "Mailbox capability lookup failed")?;
            let uid_set = uid.to_string();
            let target = encode_folder(&destination);
            if caps.has_str("MOVE") {
                session.uid_mv(&uid_set, &target).await.map_err(|_| "Mailbox MOVE failed; it may have completed, reconcile both folders before retrying")?;
            } else {
                if !caps.has_str("UIDPLUS") {
                    return Err("Mailbox server supports neither MOVE nor scoped UID EXPUNGE; no mutation was attempted".into());
                }
                // INVARIANT: async-imap quotes MOVE destinations, while COPY
                // takes a preformatted IMAP argument.
                session
                    .uid_copy(
                        &uid_set,
                        format!("\"{}\"", target.replace('\\', "\\\\").replace('"', "\\\"")),
                    )
                    .await
                    .map_err(|_| "Mailbox COPY failed; reconcile destination before retrying")?;
                session
                    .uid_store(&uid_set, "+FLAGS.SILENT (\\Deleted)")
                    .await
                    .map_err(|_| {
                        "Mailbox copy completed but source deletion failed; reconcile both folders"
                    })?
                    .try_collect::<Vec<_>>()
                    .await
                    .map_err(|_| {
                        "Mailbox copy completed but source deletion failed; reconcile both folders"
                    })?;
                session
                    .uid_expunge(&uid_set)
                    .await
                    .map_err(|_| {
                        "Mailbox copy completed but scoped expunge failed; reconcile both folders"
                    })?
                    .try_collect::<Vec<_>>()
                    .await
                    .map_err(|_| {
                        "Mailbox copy completed but scoped expunge failed; reconcile both folders"
                    })?;
            }
            result["source_uid"] = uid.into();
            result["destination"] = destination.into();
        }
        MailboxOperation::Folders {} => unreachable!(),
    }
    Ok(result)
}

#[cfg(test)]
#[path = "mailbox_tests.rs"]
mod tests;
