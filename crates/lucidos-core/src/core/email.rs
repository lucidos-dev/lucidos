use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Clone, PartialEq, Eq)]
pub enum MailPassword {
    Missing,
    Saved(String),
    /// INVARIANT: The credential holds a *secret reference* that cannot be read now. The
    /// reason never quotes a value.
    Unreadable(String),
}

impl MailPassword {
    /// INVARIANT: Whether a password is on file, readable or not. A guard that keeps the
    /// password at its host must ask this, so an outage never reads as none.
    pub fn is_on_file(&self) -> bool {
        !matches!(self, Self::Missing)
    }

    pub fn to_sign_in(&self, account: &str) -> Result<&str, String> {
        match self {
            Self::Saved(password) => Ok(password),
            Self::Missing => Err(format!(
                "Email account '{account}' has no password configured. Either enter an app \
                 password or connect an OAuth account."
            )),
            Self::Unreadable(reason) => Err(format!(
                "The password for email account '{account}' cannot be read: {reason}"
            )),
        }
    }
}

#[derive(Clone)]
pub struct EmailAccount {
    pub id: Uuid,
    pub name: String,
    pub email_address: String,
    pub imap_host: String,
    pub imap_port: i32,
    pub smtp_host: String,
    pub smtp_port: i32,
    pub username: String,
    pub password: MailPassword,
    pub use_tls: bool,
    pub require_send_confirmation: bool,
    pub oauth_account_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl std::fmt::Debug for EmailAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmailAccount")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("email_address", &self.email_address)
            .field("imap_host", &self.imap_host)
            .field("imap_port", &self.imap_port)
            .field("smtp_host", &self.smtp_host)
            .field("smtp_port", &self.smtp_port)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("use_tls", &self.use_tls)
            .field("require_send_confirmation", &self.require_send_confirmation)
            .field("oauth_account_id", &self.oauth_account_id)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct EmailAccountInfo {
    pub id: Uuid,
    pub name: String,
    pub email_address: String,
    pub imap_host: String,
    pub imap_port: i32,
    pub smtp_host: String,
    pub smtp_port: i32,
    pub username: String,
    pub use_tls: bool,
    pub require_send_confirmation: bool,
    pub oauth_account_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub struct EmailStore;

impl EmailStore {
    #[allow(clippy::too_many_arguments)]
    pub async fn upsert(
        pool: &PgPool,
        name: &str,
        email_address: &str,
        imap_host: &str,
        imap_port: i32,
        smtp_host: &str,
        smtp_port: i32,
        username: &str,
        use_tls: bool,
        require_send_confirmation: bool,
    ) -> Result<Uuid, sqlx::Error> {
        let result = sqlx::query_scalar::<_, Uuid>(
            r#"
            INSERT INTO email_accounts (name, email_address, imap_host, imap_port, smtp_host, smtp_port, username, use_tls, require_send_confirmation)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            ON CONFLICT (name) DO UPDATE SET
                email_address = EXCLUDED.email_address,
                imap_host = EXCLUDED.imap_host,
                imap_port = EXCLUDED.imap_port,
                smtp_host = EXCLUDED.smtp_host,
                smtp_port = EXCLUDED.smtp_port,
                username = EXCLUDED.username,
                use_tls = EXCLUDED.use_tls,
                require_send_confirmation = EXCLUDED.require_send_confirmation,
                updated_at = NOW()
            RETURNING id
            "#,
        )
        .bind(name)
        .bind(email_address)
        .bind(imap_host)
        .bind(imap_port)
        .bind(smtp_host)
        .bind(smtp_port)
        .bind(username)
        .bind(use_tls)
        .bind(require_send_confirmation)
        .fetch_one(pool)
        .await?;

        Ok(result)
    }

    /// The `email_accounts.name` an `email_password` credential belongs to.
    ///
    /// Normally the identity function: the credential's `service_name` IS the
    /// account name, since `auth_type` carries what the old `email:` prefix used
    /// to say.
    ///
    /// **Temporary measure**, registered in `docs/temporary-measures.md` under
    /// "`email:`-prefixed credential fallback in `get_email_password`". The strip
    /// is for the rows
    /// `20260805134838_drop_credential_name_prefixes_use_auth_type.sql` had to
    /// leave prefixed, because their bare name was already held by another
    /// non-oauth credential. Without it, editing such a credential resolves no
    /// `email_accounts` row: the settings load 404s, and the server settings
    /// write lands nowhere. Remove alongside the `get_email_password` fallback.
    pub fn account_name_for_credential(service_name: &str) -> &str {
        service_name.strip_prefix("email:").unwrap_or(service_name)
    }

    pub async fn get(pool: &PgPool, name: &str) -> Result<Option<EmailAccount>, sqlx::Error> {
        match Self::get_info(pool, name).await? {
            Some(info) => Ok(Some(with_password(pool, info).await?)),
            None => Ok(None),
        }
    }

    pub async fn get_info(
        pool: &PgPool,
        name: &str,
    ) -> Result<Option<EmailAccountInfo>, sqlx::Error> {
        sqlx::query_as::<_, EmailAccountInfo>(
            r#"
            SELECT id, name, email_address, imap_host, imap_port, smtp_host, smtp_port, username, use_tls, require_send_confirmation, oauth_account_id, created_at, updated_at
            FROM email_accounts
            WHERE name = $1
            "#,
        )
        .bind(name)
        .fetch_optional(pool)
        .await
    }

    pub async fn get_default(pool: &PgPool) -> Result<Option<EmailAccount>, sqlx::Error> {
        let info = sqlx::query_as::<_, EmailAccountInfo>(
            r#"
            SELECT id, name, email_address, imap_host, imap_port, smtp_host, smtp_port, username, use_tls, require_send_confirmation, oauth_account_id, created_at, updated_at
            FROM email_accounts
            ORDER BY created_at ASC
            LIMIT 1
            "#,
        )
        .fetch_optional(pool)
        .await?;
        match info {
            Some(info) => Ok(Some(with_password(pool, info).await?)),
            None => Ok(None),
        }
    }

    pub async fn list(pool: &PgPool) -> Result<Vec<EmailAccountInfo>, sqlx::Error> {
        sqlx::query_as::<_, EmailAccountInfo>(
            r#"
            SELECT id, name, email_address, imap_host, imap_port, smtp_host, smtp_port, username, use_tls, require_send_confirmation, oauth_account_id, created_at, updated_at
            FROM email_accounts
            ORDER BY name ASC
            "#,
        )
        .fetch_all(pool)
        .await
    }

    pub async fn link_oauth(
        pool: &PgPool,
        name: &str,
        oauth_account_id: Option<Uuid>,
    ) -> Result<bool, sqlx::Error> {
        let result = sqlx::query(
            r#"
            UPDATE email_accounts
            SET oauth_account_id = $2, updated_at = NOW()
            WHERE name = $1
            "#,
        )
        .bind(name)
        .bind(oauth_account_id)
        .execute(pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }
}

async fn with_password(pool: &PgPool, info: EmailAccountInfo) -> Result<EmailAccount, sqlx::Error> {
    let password = match crate::core::CredentialStore::get_email_password(pool, &info.name).await? {
        Some(credential) => match credential.secret(pool).await {
            Ok(password) => MailPassword::Saved(password),
            Err(reason) => MailPassword::Unreadable(reason),
        },
        None => MailPassword::Missing,
    };
    Ok(EmailAccount {
        id: info.id,
        name: info.name,
        email_address: info.email_address,
        imap_host: info.imap_host,
        imap_port: info.imap_port,
        smtp_host: info.smtp_host,
        smtp_port: info.smtp_port,
        username: info.username,
        password,
        use_tls: info.use_tls,
        require_send_confirmation: info.require_send_confirmation,
        oauth_account_id: info.oauth_account_id,
        created_at: info.created_at,
        updated_at: info.updated_at,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct EmailSummary {
    pub uid: u32,
    pub message_id: String,
    pub from: String,
    pub subject: String,
    pub date: String,
    pub preview: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct EmailAttachmentInfo {
    pub index: usize,
    pub filename: String,
    pub mime_type: String,
    pub size: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct EmailMessage {
    pub uid: u32,
    pub message_id: String,
    pub from: String,
    pub to: String,
    pub cc: String,
    pub subject: String,
    pub date: String,
    pub body: String,
    pub attachments: Vec<EmailAttachmentInfo>,
}

pub struct EmailAttachment {
    pub filename: String,
    pub mime_type: String,
    pub data: Vec<u8>,
}

/// INVARIANT: A validated attachment path (path checked, filename extracted) but file not yet read.
///
/// `Debug` carries no secret: both fields are the path the caller supplied, and
/// the refusals below already quote it back. The file CONTENTS live on
/// `EmailAttachment`, which deliberately derives nothing.
#[derive(Debug)]
pub struct ValidatedAttachment {
    pub rel_path: String,
    pub filename: String,
}

impl EmailAttachment {
    /// INVARIANT: Validate attachment paths without reading file data.
    /// Returns validated paths + basenames for use in confirmation previews.
    ///
    /// A traversal check alone is not enough here. The path joins onto the
    /// workspace `data/` dir, and the file is mailed to whatever address the
    /// caller named. So `.env` needs no `..` to leave the machine. Every
    /// attachment must name a data prefix ([`super::data_prefixes`]), the rule
    /// the file tools already apply.
    pub fn validate_paths(paths: &[String]) -> Result<Vec<ValidatedAttachment>, String> {
        let mut validated = Vec::new();
        for rel_path in paths {
            if crate::core::is_path_traversal(rel_path) {
                return Err(format!("Invalid attachment path '{}'. Paths must be relative to data/ with no '..' components.", rel_path));
            }
            let stripped = rel_path.strip_prefix("data/").unwrap_or(rel_path);
            if !super::is_known_data_prefix(stripped) {
                return Err(format!(
                    "Invalid attachment path '{rel_path}'. An attachment must sit under one of \
                     data/'s typed subdirectories ({}), not the data/ root, which holds \
                     gitignored config.",
                    super::known_data_prefixes_text()
                ));
            }
            // INVARIANT: An empty segment would turn the rest into an absolute path when
            // the containment check joins it under its tree.
            let canonical = stripped
                .split('/')
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("/");
            let filename = std::path::Path::new(&canonical)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            validated.push(ValidatedAttachment {
                rel_path: canonical,
                filename,
            });
        }
        Ok(validated)
    }

    /// INVARIANT: Read attachments from workspace data/ directory.
    /// Validates paths and reads file data in one step. A file that a symlink
    /// carries out of its typed subdirectory is refused, since the prefix test
    /// reads only the string.
    pub fn read_from_workspace(
        workspace_path: &std::path::Path,
        relative_paths: &[String],
    ) -> Result<Vec<Self>, String> {
        let validated = Self::validate_paths(relative_paths)?;
        let data_dir = workspace_path.join(super::DATA_DIR);
        let mut attachments = Vec::new();
        for v in validated {
            let full_path = super::contained_path::join_data_contained(&data_dir, &v.rel_path)
                .ok_or_else(|| {
                    format!(
                        "Invalid attachment path '{}': it resolves outside its data/ \
                         subdirectory through a symlink",
                        v.rel_path
                    )
                })?;
            let data = std::fs::read(&full_path)
                .map_err(|e| format!("Failed to read attachment '{}': {}", v.rel_path, e))?;
            let mime_type = mime_type_from_extension(&v.filename);
            attachments.push(EmailAttachment {
                filename: v.filename,
                mime_type,
                data,
            });
        }
        Ok(attachments)
    }
}

fn mime_type_from_extension(filename: &str) -> String {
    let ext = filename
        .rsplit_once('.')
        .map(|(_, e)| e)
        .unwrap_or("")
        .to_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" => "text/javascript",
        "json" => "application/json",
        "xml" => "application/xml",
        "csv" => "text/csv",
        "txt" | "md" | "log" => "text/plain",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" | "gzip" => "application/gzip",
        "tar" => "application/x-tar",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
    .to_string()
}

pub struct EmailClient;

/// INVARIANT: Reject a raw IMAP SEARCH fragment that carries a bare CR or LF.
///
/// [`build_imap_query`]'s output is interpolated verbatim into the
/// `UID SEARCH <query>` command line by `async_imap::Session::uid_search`,
/// which (unlike `select` / `create` / `rename`) does NOT run the crate's own
/// `validate_str` guard. A line break in `search` or `since` therefore ends the
/// command line, and everything after it is read by the server as a SECOND
/// command: a `read_emails` argument of
/// `ALL<CR><LF>A1 STORE 1:* +FLAGS (\Deleted)` flags the whole mailbox for
/// deletion. Both arguments come straight off the `read_emails` tool call, and
/// that tool's own results put untrusted message bodies into the model's
/// context, so the injection is reachable without a compromised user.
///
/// Neither character can appear in a legitimate criterion (RFC 3501 makes the
/// line terminator the command delimiter), so rejecting them costs no real
/// search. Mirrors async-imap's `validate_str`, which checks exactly these two.
fn reject_imap_line_break(label: &str, value: &str) -> Result<(), BoxError> {
    if value.contains(['\r', '\n']) {
        return Err(format!(
            "email {label} must not contain a line break: it is sent verbatim on the IMAP \
             command line, where a carriage return or newline would run as a second command"
        )
        .into());
    }
    Ok(())
}

/// INVARIANT: Build an IMAP SEARCH query string from optional search criteria and date filter.
/// The `search` parameter is passed through directly as IMAP criteria (e.g. `FROM "user@example.com"`).
/// Callers MUST have run [`reject_imap_line_break`] over both arguments first.
fn build_imap_query(search: Option<&str>, since: Option<&str>) -> String {
    match (search, since) {
        (Some(s), Some(d)) => format!("SINCE {} {}", d, s),
        (Some(s), None) => s.to_string(),
        (None, Some(d)) => format!("SINCE {}", d),
        (None, None) => "ALL".to_string(),
    }
}

#[derive(Debug, Clone)]
struct SanitizedExpr {
    query: Option<String>,
    exact: bool,
}

fn sanitize_search_query(query: &str) -> String {
    if query.is_ascii() {
        return query.to_string();
    }
    let tokens = tokenize_imap_query(query);
    let mut pos = 0;
    let mut kept = Vec::new();
    while pos < tokens.len() {
        if let Some(expr) = sanitize_search_expr(&tokens, &mut pos).query {
            kept.push(expr);
        }
    }
    kept.join(" ")
}

fn sanitize_search_expr(tokens: &[String], pos: &mut usize) -> SanitizedExpr {
    if *pos >= tokens.len() {
        return SanitizedExpr {
            query: None,
            exact: false,
        };
    }
    let token = &tokens[*pos];
    if token == "(" {
        *pos += 1;
        let mut parts = Vec::new();
        let mut all_exact = true;
        while *pos < tokens.len() && tokens[*pos] != ")" {
            let child = sanitize_search_expr(tokens, pos);
            if let Some(part) = child.query {
                parts.push(part);
                all_exact &= child.exact;
            } else {
                all_exact = false;
            }
        }
        if *pos < tokens.len() && tokens[*pos] == ")" {
            *pos += 1;
        }
        let query = match parts.len() {
            0 => None,
            1 => parts.into_iter().next(),
            _ => Some(format!("({})", parts.join(" "))),
        };
        return SanitizedExpr {
            exact: query.is_some() && all_exact,
            query,
        };
    }
    if token == ")" {
        *pos += 1;
        return SanitizedExpr {
            query: None,
            exact: false,
        };
    }
    let upper = token.to_ascii_uppercase();
    match upper.as_str() {
        "OR" => {
            *pos += 1;
            let a = sanitize_search_expr(tokens, pos);
            let b = sanitize_search_expr(tokens, pos);
            match (a.query, b.query) {
                (Some(qa), Some(qb)) => SanitizedExpr {
                    query: Some(format!("OR {qa} {qb}")),
                    exact: a.exact && b.exact,
                },
                _ => SanitizedExpr {
                    query: None,
                    exact: false,
                },
            }
        }
        "NOT" => {
            *pos += 1;
            let inner = sanitize_search_expr(tokens, pos);
            if inner.exact {
                if let Some(q) = inner.query {
                    return SanitizedExpr {
                        query: Some(format!("NOT {q}")),
                        exact: true,
                    };
                }
            }
            SanitizedExpr {
                query: None,
                exact: false,
            }
        }
        "CHARSET" => {
            *pos = (*pos + 2).min(tokens.len());
            SanitizedExpr {
                query: None,
                exact: false,
            }
        }
        "HEADER" => {
            let start = *pos;
            *pos = (*pos + 3).min(tokens.len());
            let slice = &tokens[start..*pos];
            let query =
                (slice.len() == 3 && slice.iter().all(|t| t.is_ascii())).then(|| slice.join(" "));
            SanitizedExpr {
                exact: query.is_some(),
                query,
            }
        }
        "FROM" | "SUBJECT" | "TO" | "CC" | "BCC" | "TEXT" | "BODY" | "SINCE" | "BEFORE" | "ON"
        | "SENTBEFORE" | "SENTSINCE" | "SENTON" | "LARGER" | "SMALLER" | "UID" | "KEYWORD"
        | "UNKEYWORD" => {
            let start = *pos;
            *pos = (*pos + 2).min(tokens.len());
            let slice = &tokens[start..*pos];
            let query =
                (slice.len() == 2 && slice.iter().all(|t| t.is_ascii())).then(|| slice.join(" "));
            SanitizedExpr {
                exact: query.is_some(),
                query,
            }
        }
        _ => {
            *pos += 1;
            let query = token.is_ascii().then(|| token.clone());
            SanitizedExpr {
                exact: query.is_some(),
                query,
            }
        }
    }
}

fn matches_search_filter(email: &EmailSummary, search: &str) -> bool {
    let criteria = parse_search_criteria(search);
    if criteria.is_empty() {
        return true;
    }
    criteria.iter().all(|c| matches_single(email, c))
}

fn matches_single(email: &EmailSummary, criterion: &SearchCriterion) -> bool {
    match criterion {
        SearchCriterion::From(term) => email.from.to_lowercase().contains(&term.to_lowercase()),
        SearchCriterion::Subject(term) => {
            email.subject.to_lowercase().contains(&term.to_lowercase())
        }
        SearchCriterion::To => true,
        SearchCriterion::Text(term) => {
            let term_lower = term.to_lowercase();
            email.from.to_lowercase().contains(&term_lower)
                || email.subject.to_lowercase().contains(&term_lower)
                || email.preview.to_lowercase().contains(&term_lower)
        }
        SearchCriterion::Or(a, b) => matches_single(email, a) || matches_single(email, b),
        SearchCriterion::Not(inner) => !matches_single(email, inner),
        SearchCriterion::All(items) => items.iter().all(|c| matches_single(email, c)),
        SearchCriterion::ServerOnly => true,
    }
}

#[derive(Debug, Clone)]
enum SearchCriterion {
    From(String),
    Subject(String),
    To,
    Text(String),
    Or(Box<SearchCriterion>, Box<SearchCriterion>),
    Not(Box<SearchCriterion>),
    All(Vec<SearchCriterion>),
    ServerOnly,
}

impl SearchCriterion {
    fn is_locally_evaluable(&self) -> bool {
        match self {
            Self::From(_) | Self::Subject(_) => true,
            Self::Or(a, b) => a.is_locally_evaluable() && b.is_locally_evaluable(),
            Self::Not(inner) => inner.is_locally_evaluable(),
            Self::All(items) => !items.is_empty() && items.iter().all(Self::is_locally_evaluable),
            Self::To | Self::Text(_) | Self::ServerOnly => false,
        }
    }
}

fn parse_search_criteria(query: &str) -> Vec<SearchCriterion> {
    let mut criteria = Vec::new();
    let tokens = tokenize_imap_query(query);
    let mut i = 0;
    while i < tokens.len() {
        criteria.push(parse_single_criterion(&tokens, &mut i));
    }
    criteria
}

fn parse_single_criterion(tokens: &[String], pos: &mut usize) -> SearchCriterion {
    if *pos >= tokens.len() {
        return SearchCriterion::ServerOnly;
    }
    if tokens[*pos] == "(" {
        *pos += 1;
        let mut items = Vec::new();
        while *pos < tokens.len() && tokens[*pos] != ")" {
            items.push(parse_single_criterion(tokens, pos));
        }
        if *pos < tokens.len() && tokens[*pos] == ")" {
            *pos += 1;
        }
        return SearchCriterion::All(items);
    }
    let token_upper = tokens[*pos].to_uppercase();
    match token_upper.as_str() {
        "OR" => {
            *pos += 1;
            let a = parse_single_criterion(tokens, pos);
            let b = parse_single_criterion(tokens, pos);
            SearchCriterion::Or(Box::new(a), Box::new(b))
        }
        "NOT" => {
            *pos += 1;
            let inner = parse_single_criterion(tokens, pos);
            if inner.is_locally_evaluable() {
                SearchCriterion::Not(Box::new(inner))
            } else {
                SearchCriterion::ServerOnly
            }
        }
        "HEADER" => {
            *pos = (*pos + 3).min(tokens.len());
            SearchCriterion::ServerOnly
        }
        "FROM" | "SUBJECT" | "TO" | "CC" | "BCC" | "TEXT" | "BODY" => {
            *pos += 1;
            if *pos < tokens.len() {
                let value = unquote(&tokens[*pos]);
                *pos += 1;
                match token_upper.as_str() {
                    "FROM" => SearchCriterion::From(value),
                    "SUBJECT" => SearchCriterion::Subject(value),
                    "TO" | "CC" | "BCC" => SearchCriterion::To,
                    _ => SearchCriterion::Text(value),
                }
            } else {
                SearchCriterion::ServerOnly
            }
        }
        "SINCE" | "BEFORE" | "ON" | "SENTBEFORE" | "SENTSINCE" | "SENTON" | "LARGER"
        | "SMALLER" | "UID" | "KEYWORD" | "UNKEYWORD" | "CHARSET" => {
            *pos = (*pos + 2).min(tokens.len());
            SearchCriterion::ServerOnly
        }
        _ => {
            *pos += 1;
            SearchCriterion::ServerOnly
        }
    }
}

fn tokenize_imap_query(query: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in query.chars() {
        if in_quotes {
            current.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
        } else if ch == '"' {
            in_quotes = true;
            current.push(ch);
        } else if ch == '(' || ch == ')' {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            tokens.push(ch.to_string());
        } else if ch.is_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn unquote(s: &str) -> String {
    let Some(inner) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return s.to_string();
    };
    let mut out = String::with_capacity(inner.len());
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else {
            out.push(ch);
        }
    }
    if escaped {
        out.push('\\');
    }
    out
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

fn format_address(addr: Option<&mail_parser::Address<'_>>) -> String {
    let Some(addr) = addr else {
        return String::new();
    };
    let parts: Vec<String> = addr
        .iter()
        .map(|a| {
            let email = a.address().unwrap_or("");
            match a.name() {
                Some(name) => format!("{} <{}>", name, email),
                None => email.to_string(),
            }
        })
        .collect();
    parts.join(", ")
}

fn mime_type_from_content_type(ct: Option<&mail_parser::ContentType<'_>>) -> String {
    ct.map(|ct| {
        let ctype = ct.ctype();
        let sub = ct.subtype().unwrap_or("octet-stream");
        format!("{}/{}", ctype, sub)
    })
    .unwrap_or_else(|| "application/octet-stream".to_string())
}

fn fallback_attachment_name(part: &mail_parser::MessagePart<'_>) -> String {
    use mail_parser::MimeHeaders;
    let ct: Option<&mail_parser::ContentType<'_>> = part.content_type();
    ct.and_then(|ct| match ct.subtype().unwrap_or("bin") {
        "pdf" => Some("attachment.pdf"),
        "png" => Some("attachment.png"),
        "jpeg" => Some("attachment.jpeg"),
        "gif" => Some("attachment.gif"),
        _ => None,
    })
    .unwrap_or("attachment.bin")
    .to_string()
}

fn extract_attachment_info(parsed: &mail_parser::Message<'_>) -> Vec<EmailAttachmentInfo> {
    use mail_parser::MimeHeaders;

    let mut attachments = Vec::new();
    let count = parsed.attachment_count();
    for i in 0..count {
        if let Some(part) = parsed.attachment(i) {
            let filename = part
                .attachment_name()
                .map(|s| s.to_string())
                .unwrap_or_else(|| fallback_attachment_name(part));

            let ct: Option<&mail_parser::ContentType<'_>> = part.content_type();
            let mime_type = mime_type_from_content_type(ct);
            let size = part.contents().len();

            attachments.push(EmailAttachmentInfo {
                index: i,
                filename,
                mime_type,
                size,
            });
        }
    }
    attachments
}

fn strip_html_tags(html: &str) -> String {
    let mut result = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => result.push(ch),
            _ => {}
        }
    }
    result.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Debug)]
enum ImapStream {
    Plain(tokio::net::TcpStream),
    Tls(tokio_native_tls::TlsStream<tokio::net::TcpStream>),
}

impl tokio::io::AsyncRead for ImapStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            ImapStream::Plain(s) => std::pin::Pin::new(s).poll_read(cx, buf),
            ImapStream::Tls(s) => std::pin::Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl tokio::io::AsyncWrite for ImapStream {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        match self.get_mut() {
            ImapStream::Plain(s) => std::pin::Pin::new(s).poll_write(cx, buf),
            ImapStream::Tls(s) => std::pin::Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            ImapStream::Plain(s) => std::pin::Pin::new(s).poll_flush(cx),
            ImapStream::Tls(s) => std::pin::Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            ImapStream::Plain(s) => std::pin::Pin::new(s).poll_shutdown(cx),
            ImapStream::Tls(s) => std::pin::Pin::new(s).poll_shutdown(cx),
        }
    }
}

struct XOAuth2 {
    user: String,
    access_token: String,
}

impl async_imap::Authenticator for &XOAuth2 {
    type Response = String;

    fn process(&mut self, _challenge: &[u8]) -> Self::Response {
        format!(
            "user={}\x01auth=Bearer {}\x01\x01",
            self.user, self.access_token
        )
    }
}

const IMAP_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

async fn imap_connect(
    account: &EmailAccount,
    oauth_access_token: Option<&str>,
) -> Result<async_imap::Session<ImapStream>, BoxError> {
    imap_connect_with_timeout(account, oauth_access_token, IMAP_CONNECT_TIMEOUT).await
}

async fn imap_connect_with_timeout(
    account: &EmailAccount,
    oauth_access_token: Option<&str>,
    connect_timeout: std::time::Duration,
) -> Result<async_imap::Session<ImapStream>, BoxError> {
    tokio::time::timeout(
        connect_timeout,
        imap_connect_unbounded(account, oauth_access_token),
    )
    .await
    .map_err(|_| {
        format!(
            "IMAP connect to {}:{} timed out after {}s — the server did not respond \
             (network may block IMAP, or the server is stalled)",
            account.imap_host,
            account.imap_port,
            connect_timeout.as_secs()
        )
    })?
}

async fn imap_connect_unbounded(
    account: &EmailAccount,
    oauth_access_token: Option<&str>,
) -> Result<async_imap::Session<ImapStream>, BoxError> {
    let addr = (account.imap_host.as_str(), account.imap_port as u16);
    let tcp = tokio::net::TcpStream::connect(addr).await?;

    let stream = if account.use_tls {
        let connector = native_tls::TlsConnector::new()?;
        let connector = tokio_native_tls::TlsConnector::from(connector);
        let tls_stream = connector.connect(&account.imap_host, tcp).await?;
        ImapStream::Tls(tls_stream)
    } else {
        ImapStream::Plain(tcp)
    };

    let mut client = async_imap::Client::new(stream);
    client
        .read_response()
        .await
        .ok_or("No greeting from IMAP server")??;

    let session = if let Some(token) = oauth_access_token {
        let auth = XOAuth2 {
            user: account.username.clone(),
            access_token: token.to_string(),
        };
        client
            .authenticate("XOAUTH2", &auth)
            .await
            .map_err(|(err, _)| err)?
    } else {
        client
            .login(
                &account.username,
                account.password.to_sign_in(&account.name)?,
            )
            .await
            .map_err(|(err, _)| err)?
    };

    Ok(session)
}

#[path = "email_client.rs"]
mod email_client;

pub mod destination;
pub mod mail_command;
pub mod mailbox;

#[cfg(test)]
#[path = "email_tests.rs"]
mod tests;
