use crate::diagnostic_log::{query as log_query, writer::Record};
use lucidos_diagnostic_log::bundle::{
    Bundle, Note, ReportContext, MAX_COMPRESSED_BYTES, MAX_EXPANDED_BYTES, MAX_NOTE_CHARS,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::Read;
use uuid::Uuid;

type Error = Box<dyn std::error::Error + Send + Sync>;
pub(crate) const INBOX_RETENTION_DAYS: i32 = 90;
// INVARIANT: Count such notes after secret masking, which can expand the owner's text.
const MAX_MASKED_NOTE_BYTES: usize = MAX_NOTE_CHARS * 32;

pub fn decode(bytes: &[u8]) -> Result<Bundle, Error> {
    decode_with_limits(bytes, MAX_COMPRESSED_BYTES, MAX_EXPANDED_BYTES)
}

fn decode_with_limits(bytes: &[u8], compressed: usize, expanded: usize) -> Result<Bundle, Error> {
    if bytes.is_empty() || bytes.len() > compressed {
        return Err("Diagnostic compressed size limit exceeded".into());
    }
    let mut json = Vec::new();
    let mut decoder = zstd::stream::read::Decoder::new(bytes)?;
    // INVARIANT: The producer uses zstd's ordinary small window. Bound decoder memory as
    // well as output; a hostile frame must not request a multi-gigabyte window.
    decoder.window_log_max(23)?;
    decoder.take(expanded as u64 + 1).read_to_end(&mut json)?;
    if json.len() > expanded {
        return Err("Diagnostic expanded size limit exceeded".into());
    }
    let bundle: Bundle = serde_json::from_slice(&json)?;
    if bundle.manifest.format_version != 1 {
        return Err("Unsupported diagnostic bundle version".into());
    }
    if bundle
        .manifest
        .note
        .as_ref()
        .is_some_and(|note| note.as_str().len() > MAX_MASKED_NOTE_BYTES)
    {
        return Err("Diagnostic note exceeds the wire size limit".into());
    }
    let mut previous = None;
    for line in &bundle.timeline {
        let ts = chrono::DateTime::parse_from_rfc3339(&line.ts)?;
        if ts.offset().local_minus_utc() != 0 || previous.is_some_and(|prev| prev > ts) {
            return Err("Diagnostic timeline must be ordered UTC".into());
        }
        previous = Some(ts);
    }
    Ok(bundle)
}

/// INVARIANT: A validated delivery. The stable identity is scoped by authenticated origin,
/// so two senders using the same delivery key cannot overwrite one another.
pub struct Incoming {
    id: Uuid,
    origin: String,
    digest: String,
    payload: Vec<u8>,
}

impl Incoming {
    pub(crate) fn id(&self) -> Uuid {
        self.id
    }
    pub(crate) fn origin(&self) -> &str {
        &self.origin
    }
    pub(crate) fn digest(&self) -> &str {
        &self.digest
    }
    pub(crate) fn payload(&self) -> &[u8] {
        &self.payload
    }

    pub fn new(origin: &str, delivery_key: &str, bytes: &[u8]) -> Result<Self, Error> {
        Self::prepare(origin, Some(delivery_key), bytes)
    }

    pub fn from_file(bytes: &[u8]) -> Result<Self, Error> {
        Self::prepare("diagnostic-import", None, bytes)
    }

    fn prepare(origin: &str, delivery_key: Option<&str>, bytes: &[u8]) -> Result<Self, Error> {
        if origin.is_empty()
            || origin.len() > 256
            || origin.contains('\0')
            || delivery_key.is_some_and(|key| key.is_empty() || key.len() > 256)
        {
            return Err("Invalid diagnostic delivery identity".into());
        }
        let bundle = decode(bytes)?;
        let json = serde_json::to_vec(&bundle)?;
        let digest = format!("{:x}", Sha256::digest(&json));
        let payload = zstd::stream::encode_all(json.as_slice(), 3)?;
        if payload.len() > MAX_COMPRESSED_BYTES {
            return Err("Diagnostic compressed size limit exceeded".into());
        }
        let delivery_key = delivery_key.unwrap_or(&digest);
        let identity =
            Sha256::digest(format!("diagnostic-bundle/v1\0{origin}\0{delivery_key}").as_bytes());
        let mut id = [0; 16];
        id.copy_from_slice(&identity[..16]);
        Ok(Self {
            id: Uuid::from_bytes(id),
            origin: origin.into(),
            digest,
            payload,
        })
    }
}

pub fn query(bundle: Bundle, query: &log_query::Query) -> std::io::Result<log_query::QueryResult> {
    log_query::run_records(
        query,
        bundle.timeline.into_iter().map(|line| Record {
            ts: line.ts,
            pid: line.pid,
            label: serde_json::to_value(line.source)
                .expect("Source serializes")
                .as_str()
                .expect("Source is a string")
                .to_owned(),
            msg: line.message,
            line: None,
        }),
    )
}

#[derive(Debug, Serialize)]
pub struct InboxQueryResult {
    #[serde(flatten)]
    pub timeline: log_query::QueryResult,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<Note>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<ReportContext>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct InboxEntry {
    id: Uuid,
    origin: String,
    digest: String,
    size_bytes: i32,
    received: chrono::DateTime<chrono::Utc>,
}

pub async fn list_received(
    pool: &sqlx::PgPool,
    limit: i64,
    offset: i64,
) -> Result<Vec<InboxEntry>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, origin, digest, octet_length(payload) AS size_bytes, received
         FROM diagnostic_bundles WHERE received > now() - make_interval(days => $1)
         ORDER BY received DESC, id DESC LIMIT $2 OFFSET $3",
    )
    .bind(INBOX_RETENTION_DAYS)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await
}

pub async fn query_received(
    pool: &sqlx::PgPool,
    id: Uuid,
    filter: &log_query::Query,
) -> Result<Option<InboxQueryResult>, Error> {
    // INVARIANT: Bound retained compressed payloads and expanded parsing together. A
    // bounded response must not permit unbounded concurrent inbox scans.
    static SCANS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let permit = SCANS
        .try_acquire()
        .map_err(|_| "Diagnostic inbox query busy")?;
    let payload: Option<Vec<u8>> = sqlx::query_scalar("SELECT payload FROM diagnostic_bundles WHERE id = $1 AND received > now() - make_interval(days => $2)")
        .bind(id).bind(INBOX_RETENTION_DAYS).fetch_optional(pool).await?;
    let filter = filter.clone();
    tokio::task::spawn_blocking(move || {
        // INVARIANT: A canceled HTTP future cannot release the slot while parsing lives.
        let _permit = permit;
        payload
            .map(|bytes| {
                let mut bundle = decode(&bytes)?;
                let note = bundle.manifest.note.take();
                let context = bundle.manifest.context;
                let timeline = query(bundle, &filter)?.into_public();
                Ok(InboxQueryResult {
                    timeline,
                    note,
                    context,
                })
            })
            .transpose()
    })
    .await?
}

#[cfg(test)]
#[path = "diagnostic_bundles_tests.rs"]
mod tests;
