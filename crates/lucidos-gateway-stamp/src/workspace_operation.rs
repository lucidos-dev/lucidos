//! Closed workspace operations and operation-bound attestations.
//!
//! These contracts confer no authority by themselves. The source engine must
//! verify its agent origin; gateways must verify the current directional pairing
//! and any required return access grant before dispatch. A spawn additionally
//! carries the source engine's existing spawn-gate verdict.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub const PROTOCOL_HEADER: &str = "x-lucidos-workspace-operation-protocol";
pub const PROTOCOL_VERSION: &str = "1";

/// The refusal `reason` when an act's target was not created by the caller's
/// workspace. Nothing ran, so a client may take another route.
pub const NOT_OWNING_AGENT: &str = "not_owning_agent";

pub const HEADER_SPAWN_WORKSPACE: &str = "x-lucidos-spawn-workspace";
pub const ACK_SPAWN_WORKSPACE: &str = "workspace_id";

/// The engine route, under `/api/v1`, a gateway posts a routed read to.
pub const RECEIVE_ROUTE: &str = "/workspace-operations/receive";

/// The engine route, under `/api/v1`, a gateway posts a routed spawn to. Only
/// an engine that enforces the remote start setting serves it. An older
/// engine answers 404 and starts nothing, so the gateway refuses the start.
pub const RECEIVE_START_ROUTE: &str = "/workspace-operations/receive-start";

/// The engine route, under `/api/v1`, a gateway posts an owning agent's act
/// to. The gateway sends one only to a machine-made workspace whose registry
/// names the caller's workspace as its creator.
pub const RECEIVE_ACT_ROUTE: &str = "/workspace-operations/receive-act";

/// The engine route for an operation of `kind`.
pub fn receive_route(kind: OperationKind) -> &'static str {
    match kind {
        OperationKind::Read => RECEIVE_ROUTE,
        OperationKind::Spawn => RECEIVE_START_ROUTE,
        OperationKind::Act => RECEIVE_ACT_ROUTE,
    }
}

/// Each kind signs under its own claim kind, even with equal fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OperationKind {
    Read,
    Spawn,
    Act,
}

/// The complete operation. No caller can supply an HTTP method or path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum WorkspaceOperation {
    Read {
        request: ReadRequest,
    },
    /// The existing chat/stream body. Source and target still validate its
    /// schema and enforce agent mode, provenance and the source spawn verdict.
    Spawn {
        body: Map<String, Value>,
    },
    /// An owning agent acting in the machine-made workspace it created.
    Act {
        request: ActRequest,
    },
}

impl WorkspaceOperation {
    pub fn kind(&self) -> OperationKind {
        match self {
            Self::Read { .. } => OperationKind::Read,
            Self::Spawn { .. } => OperationKind::Spawn,
            Self::Act { .. } => OperationKind::Act,
        }
    }

    /// Hash canonical JSON, including the operation kind and every argument.
    /// Object key ordering is insignificant, including under serde_json's
    /// `preserve_order` feature; array order and scalar values are significant.
    pub fn digest(&self) -> Result<String, &'static str> {
        match self {
            Self::Read { request } => {
                request.path()?;
            }
            Self::Act { request } => {
                request.resolve()?;
            }
            Self::Spawn { .. } => {}
        }
        let value = serde_json::to_value(self).map_err(|_| "Invalid operation arguments.")?;
        let mut bytes = Vec::new();
        canonical_json(&value, &mut bytes)?;
        Ok(crate::hex(&Sha256::digest(bytes)))
    }
}

fn canonical_json(value: &Value, out: &mut Vec<u8>) -> Result<(), &'static str> {
    match value {
        Value::Object(object) => {
            out.push(b'{');
            let mut entries: Vec<_> = object.iter().collect();
            entries.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
            for (i, (key, value)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, key).map_err(|_| "Invalid argument key.")?;
                out.push(b':');
                canonical_json(value, out)?;
            }
            out.push(b'}');
        }
        Value::Array(array) => {
            out.push(b'[');
            for (i, value) in array.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                canonical_json(value, out)?;
            }
            out.push(b']');
        }
        _ => serde_json::to_writer(out, value).map_err(|_| "Invalid argument value.")?,
    }
    Ok(())
}

/// Every allowed read names a single existing API handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReadKind {
    WorkspaceTargets,
    ThreadSummary,
    ThreadMessages,
    ThreadLiveness,
    ThreadsLiveness,
    Threads,
    ThreadsCount,
    Events,
    EventsCount,
    IntelligenceLadder,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRequest {
    pub kind: ReadKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// Only the operation's explicit query keys are accepted. Values are
    /// passed as encoded query pairs, never appended to a URI as raw text.
    #[serde(default)]
    pub query: BTreeMap<String, String>,
}

impl ReadRequest {
    /// Validate the closed operation and construct its path. A thread id
    /// cannot inject another path, encoded path, query, fragment or authority.
    /// The existing handler remains responsible for query value validation.
    pub fn path(&self) -> Result<String, &'static str> {
        let allowed: &[&str] = match self.kind {
            ReadKind::WorkspaceTargets => &[],
            ReadKind::ThreadSummary | ReadKind::ThreadMessages | ReadKind::ThreadLiveness => &[],
            ReadKind::ThreadsLiveness => &["ids"],
            ReadKind::Threads | ReadKind::ThreadsCount => &[
                "active",
                "status",
                "source",
                "limit",
                "parent",
                "parents",
                "has_draft",
                "change_state",
            ],
            ReadKind::Events => &[
                "type",
                "event_type",
                "event_types",
                "thread_ids",
                "since",
                "until",
                "before_event_id",
                "after_event_id",
                "after_sequence",
                "through_sequence",
                "after_restore",
                "limit",
                "byte_limit",
                "event_id",
            ],
            ReadKind::EventsCount => &["type", "since", "until"],
            ReadKind::IntelligenceLadder => &["surface"],
        };
        if self
            .query
            .keys()
            .any(|key| !allowed.contains(&key.as_str()))
        {
            return Err("This query parameter is not allowed for this read.");
        }
        if self
            .thread_id
            .as_deref()
            .is_some_and(|id| !crate::is_plain_target(id))
        {
            return Err("The thread id must be a plain path segment.");
        }
        match self.kind {
            ReadKind::WorkspaceTargets => {
                if self.thread_id.is_some() {
                    return Err("Workspace discovery does not select a thread.");
                }
                Ok("/api/v1/workspace-targets".into())
            }
            ReadKind::ThreadSummary | ReadKind::ThreadMessages | ReadKind::ThreadLiveness => {
                let thread = self
                    .thread_id
                    .as_deref()
                    .ok_or("This read needs a thread id.")?;
                let suffix = match self.kind {
                    ReadKind::ThreadMessages => "/messages",
                    ReadKind::ThreadLiveness => "/liveness",
                    _ => "",
                };
                Ok(format!("/api/v1/threads/{thread}{suffix}"))
            }
            ReadKind::Threads | ReadKind::ThreadsCount if self.thread_id.is_some() => {
                Err("Thread listing uses filters, not a thread id.")
            }
            ReadKind::ThreadsLiveness if self.thread_id.is_some() => {
                Err("Batch liveness uses ids, without a thread id path parameter.")
            }
            ReadKind::ThreadsLiveness => Ok("/api/v1/threads/liveness".into()),
            ReadKind::Threads => Ok("/api/v1/threads/list".into()),
            ReadKind::ThreadsCount => Ok("/api/v1/threads/count".into()),
            ReadKind::Events => Ok("/api/v1/events/query".into()),
            ReadKind::EventsCount => Ok("/api/v1/events/count".into()),
            ReadKind::IntelligenceLadder => {
                if self.thread_id.is_some() && self.query.contains_key("surface") {
                    return Err("Select a ladder by thread or surface, not both.");
                }
                Ok("/api/v1/intelligence-ladder".into())
            }
        }
    }

    pub fn query_pairs(&self) -> Result<Vec<(String, String)>, &'static str> {
        self.path()?;
        let mut query: Vec<_> = self
            .query
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if matches!(
            self.kind,
            ReadKind::Events | ReadKind::EventsCount | ReadKind::IntelligenceLadder
        ) {
            if let Some(thread) = &self.thread_id {
                query.push(("thread_id".into(), thread.clone()));
            }
        }
        Ok(query)
    }
}

/// What an owning agent may do in its machine-made workspace. Each action
/// names one existing engine handler. The target derives the method and path,
/// so no caller supplies either.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ActRequest {
    ThreadArchive {
        thread_id: String,
    },
    ThreadCancel {
        thread_id: String,
    },
    ThreadContinue {
        thread_id: String,
    },
    ThreadFollowUp {
        thread_id: String,
        message: String,
        #[serde(default)]
        urgent: bool,
    },
    /// Pick an option on, or type an answer to, an open question card.
    CardAnswer {
        thread_id: String,
        tool_use_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        option_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    CardDismiss {
        thread_id: String,
        tool_use_id: String,
    },
    ChangeList,
    ChangeApply {
        change_id: String,
    },
    ChangeApplyAll,
    ChangeDiscard {
        change_id: String,
    },
    ChangeDiscardAll,
    ChangeSetAside {
        change_id: String,
    },
    ChangeBringBack {
        change_id: String,
    },
    ChangeRevert {
        change_id: String,
    },
    DataList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pattern: Option<String>,
    },
    DataRead {
        path: String,
    },
    /// The file's bytes travel base64-encoded, so the digest covers them.
    DataWrite {
        path: String,
        content_base64: String,
    },
    DataDelete {
        path: String,
    },
    PreferencesGet,
    PreferenceSet {
        key: String,
        value: String,
    },
    PreferenceReset {
        key: String,
    },
    PermissionsList {
        #[serde(default)]
        all: bool,
    },
    PermissionRevoke {
        permission_id: String,
    },
    /// The workspace's standing coding-agent tool grants, one rule per line.
    StandingGrantsGet,
    StandingGrantsSet {
        contents: String,
    },
    SnapshotList,
    SnapshotGet {
        handle: String,
    },
    SnapshotCreate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default)]
        keep: bool,
    },
    /// `expected_workspace_id` binds the restore to the workspace it names.
    SnapshotRestore {
        handle: String,
        expected_workspace_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// One SQL statement, read-only, as the target's agent role.
    DbQuery {
        sql: String,
    },
    /// One SQL statement in a read-write transaction, as the target's agent
    /// role. It holds exactly the rights the target's own agents hold.
    DbExec {
        sql: String,
    },
    /// One edit to an intelligence ladder. The source spends the owner's
    /// `edit-intelligence-ladder` grant for this workspace before it routes one.
    IntelligenceLadderEdit {
        surface: String,
        #[serde(default)]
        reason: String,
        edit: LadderEdit,
    },
}

/// Each ladder edit resolves to one `/api/v1/intelligence-ladder` POST.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum LadderEdit {
    Reset,
    CopyFromChat,
    TurnOn {
        model: String,
        effort: String,
    },
    TurnOff {
        model: String,
        effort: String,
    },
    #[serde(rename = "set-rungs")]
    SetIntelligenceRungs {
        #[serde(rename = "rungs")]
        intelligence_rungs: Vec<IntelligenceRungPair>,
    },
    RemoveModel {
        model: String,
    },
    Sort,
    SetDefault {
        model: String,
        effort: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntelligenceRungPair {
    pub model: String,
    pub effort: String,
}

/// The most rungs one `set-rungs` edit names.
pub const MAX_INTELLIGENCE_RUNGS: usize = 256;

/// The engine route, under `/api/v1`, that runs an owning agent's SQL. Only
/// the receive-act router serves it.
pub const OWNING_AGENT_SQL_PATH: &str = "/api/v1/owning-agent/sql";

/// How long a gateway waits on one engine hop of a routed operation.
pub const ENGINE_HOP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// How long an owning agent's SQL statement may run. It ends well inside
/// [`ENGINE_HOP_TIMEOUT`], so the caller hears the statement's real outcome.
pub const OWNING_AGENT_SQL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

const _: () = assert!(OWNING_AGENT_SQL_TIMEOUT.as_secs() + 5 <= ENGINE_HOP_TIMEOUT.as_secs());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActMethod {
    Get,
    Post,
    Put,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActBody {
    Empty,
    Json(Value),
    Bytes(Vec<u8>),
}

/// The engine handler an [`ActRequest`] reaches, under `/api/v1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActRoute {
    pub method: ActMethod,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub body: ActBody,
}

impl ActRoute {
    /// Whether the act changes the workspace. The target records each one
    /// before its handler runs.
    pub fn mutates(&self) -> bool {
        self.method != ActMethod::Get
    }
}

/// The largest file an owning agent writes in one act, after decoding.
pub const MAX_ACT_WRITE_BYTES: usize = 16 * 1024 * 1024;

/// The largest signed operation a gateway or engine accepts: the base64 of
/// the largest act write, plus room for the envelope.
pub const MAX_OPERATION_BODY_BYTES: usize = MAX_ACT_WRITE_BYTES / 3 * 4 + 256 * 1024;

const MAX_ACT_TEXT_BYTES: usize = 64 * 1024;

/// A `data/`-relative path that stays one route: no empty, `.` or `..`
/// segment, and nothing a URL parser would read as a query or an escape.
fn validate_data_path(path: &str) -> Result<(), &'static str> {
    let safe_segment = |segment: &str| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && !segment
                .chars()
                .any(|c| c.is_control() || matches!(c, '\\' | '%' | '?' | '#'))
    };
    if path.len() <= 1024 && path.split('/').all(safe_segment) {
        Ok(())
    } else {
        Err("A data path must be relative, with no empty, `.` or `..` segment, and no `\\`, `%`, `?` or `#`.")
    }
}

fn bounded_text(text: &str, empty_allowed: bool) -> Result<(), &'static str> {
    if text.len() > MAX_ACT_TEXT_BYTES {
        Err("An act's text argument is too long.")
    } else if !empty_allowed && text.trim().is_empty() {
        Err("An act's text argument must not be empty.")
    } else {
        Ok(())
    }
}

fn decode_content(text: &str) -> Result<Vec<u8>, &'static str> {
    use base64::Engine as _;
    if text.len() / 4 * 3 > MAX_ACT_WRITE_BYTES + 2 {
        return Err("The file is larger than an act may write.");
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(text)
        .map_err(|_| "The file content must be standard padded base64.")?;
    if bytes.len() > MAX_ACT_WRITE_BYTES {
        return Err("The file is larger than an act may write.");
    }
    Ok(bytes)
}

impl ActRequest {
    /// The action's wire name, as the target records it.
    pub fn name(&self) -> String {
        serde_json::to_value(self)
            .ok()
            .and_then(|value| value["action"].as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    /// Validate every argument and construct the handler's route. An id
    /// cannot inject another path, query, fragment or authority.
    pub fn resolve(&self) -> Result<ActRoute, &'static str> {
        use serde_json::json;
        use ActMethod::{Delete, Get, Post, Put};
        let plain = |id: &str| {
            if crate::is_plain_target(id) && id.len() <= 128 {
                Ok(())
            } else {
                Err("An act's id must be a plain path segment.")
            }
        };
        let route = |method, path: String| ActRoute {
            method,
            path,
            query: Vec::new(),
            body: ActBody::Empty,
        };
        let with_query = |method, path: &str, key: &str, value: &str| ActRoute {
            method,
            path: path.to_owned(),
            query: vec![(key.to_owned(), value.to_owned())],
            body: ActBody::Empty,
        };
        let with_json = |method, path: String, body: Value| ActRoute {
            method,
            path,
            query: Vec::new(),
            body: ActBody::Json(body),
        };
        Ok(match self {
            Self::ThreadArchive { thread_id } => {
                plain(thread_id)?;
                route(Post, format!("/api/v1/threads/{thread_id}/archive"))
            }
            Self::ThreadCancel { thread_id } => {
                plain(thread_id)?;
                with_query(Post, "/api/v1/chat/cancel", "thread_id", thread_id)
            }
            Self::ThreadContinue { thread_id } => {
                plain(thread_id)?;
                route(Post, format!("/api/v1/threads/{thread_id}/continue"))
            }
            Self::ThreadFollowUp {
                thread_id,
                message,
                urgent,
            } => {
                plain(thread_id)?;
                bounded_text(message, false)?;
                with_json(
                    Post,
                    format!("/api/v1/threads/{thread_id}/follow-up"),
                    json!({ "message": message, "urgent": urgent }),
                )
            }
            Self::CardAnswer {
                thread_id,
                tool_use_id,
                option_id,
                text,
            } => {
                plain(thread_id)?;
                bounded_text(tool_use_id, false)?;
                let answer = match (option_id, text) {
                    (Some(option_id), None) => {
                        bounded_text(option_id, false)?;
                        json!({ "kind": "Selected", "option_id": option_id })
                    }
                    (None, Some(text)) => {
                        bounded_text(text, false)?;
                        json!({ "kind": "FreeText", "text": text })
                    }
                    _ => return Err("A card answer picks one option or types one answer."),
                };
                with_json(
                    Post,
                    format!("/api/v1/threads/{thread_id}/answer-question"),
                    json!({ "tool_use_id": tool_use_id, "answer": answer }),
                )
            }
            Self::CardDismiss {
                thread_id,
                tool_use_id,
            } => {
                plain(thread_id)?;
                bounded_text(tool_use_id, false)?;
                with_json(
                    Post,
                    format!("/api/v1/threads/{thread_id}/answer-question"),
                    json!({ "tool_use_id": tool_use_id, "answer": { "kind": "Canceled" } }),
                )
            }
            Self::ChangeList => route(Get, "/api/v1/changes".to_owned()),
            Self::ChangeApplyAll => route(Post, "/api/v1/changes/apply-all".to_owned()),
            Self::ChangeDiscardAll => route(Post, "/api/v1/changes/discard-all".to_owned()),
            Self::ChangeApply { change_id }
            | Self::ChangeDiscard { change_id }
            | Self::ChangeSetAside { change_id }
            | Self::ChangeBringBack { change_id }
            | Self::ChangeRevert { change_id } => {
                plain(change_id)?;
                let verb = match self {
                    Self::ChangeApply { .. } => "apply",
                    Self::ChangeDiscard { .. } => "discard",
                    Self::ChangeSetAside { .. } => "set-aside",
                    Self::ChangeBringBack { .. } => "bring-back",
                    _ => "revert",
                };
                route(Post, format!("/api/v1/changes/{change_id}/{verb}"))
            }
            Self::DataList { pattern: None } => route(Get, "/api/v1/data".to_owned()),
            Self::DataList {
                pattern: Some(pattern),
            } => {
                bounded_text(pattern, false)?;
                with_query(Get, "/api/v1/data", "pattern", pattern)
            }
            Self::DataRead { path } | Self::DataDelete { path } => {
                validate_data_path(path)?;
                let method = if matches!(self, Self::DataRead { .. }) {
                    Get
                } else {
                    Delete
                };
                route(method, format!("/api/v1/data/{path}"))
            }
            Self::DataWrite {
                path,
                content_base64,
            } => {
                validate_data_path(path)?;
                ActRoute {
                    body: ActBody::Bytes(decode_content(content_base64)?),
                    ..route(Put, format!("/api/v1/data/{path}"))
                }
            }
            Self::PreferencesGet => route(Get, "/api/v1/preferences".to_owned()),
            Self::PreferenceSet { key, value } => {
                plain(key)?;
                bounded_text(value, true)?;
                ActRoute {
                    query: vec![("key".to_owned(), key.clone())],
                    ..with_json(
                        Put,
                        "/api/v1/preferences".to_owned(),
                        json!({ "value": value }),
                    )
                }
            }
            Self::PreferenceReset { key } => {
                plain(key)?;
                with_query(Delete, "/api/v1/preferences", "key", key)
            }
            Self::PermissionsList { all: false } => route(Get, "/api/v1/permissions".to_owned()),
            Self::PermissionsList { all: true } => {
                with_query(Get, "/api/v1/permissions", "all", "true")
            }
            Self::PermissionRevoke { permission_id } => {
                plain(permission_id)?;
                route(Delete, format!("/api/v1/permissions/{permission_id}"))
            }
            Self::StandingGrantsGet => route(Get, "/api/v1/cc-allowed-tools".to_owned()),
            Self::StandingGrantsSet { contents } => {
                bounded_text(contents, true)?;
                with_json(
                    Put,
                    "/api/v1/cc-allowed-tools".to_owned(),
                    json!({ "contents": contents }),
                )
            }
            Self::SnapshotList => route(Get, "/api/v1/snapshots".to_owned()),
            Self::SnapshotGet { handle } => {
                plain(handle)?;
                route(Get, format!("/api/v1/snapshots/{handle}"))
            }
            Self::SnapshotCreate { label, keep } => {
                if let Some(label) = label {
                    bounded_text(label, false)?;
                }
                with_json(
                    Post,
                    "/api/v1/snapshots".to_owned(),
                    json!({ "label": label, "keep": keep }),
                )
            }
            Self::DbQuery { sql } => {
                bounded_text(sql, false)?;
                with_query(Get, OWNING_AGENT_SQL_PATH, "sql", sql)
            }
            Self::DbExec { sql } => {
                bounded_text(sql, false)?;
                with_json(
                    Post,
                    OWNING_AGENT_SQL_PATH.to_owned(),
                    json!({ "sql": sql }),
                )
            }
            Self::SnapshotRestore {
                handle,
                expected_workspace_id,
                reason,
            } => {
                plain(handle)?;
                plain(expected_workspace_id)?;
                if let Some(reason) = reason {
                    bounded_text(reason, false)?;
                }
                with_json(
                    Post,
                    format!("/api/v1/snapshots/{handle}/restore"),
                    json!({
                        "expected_workspace_id": expected_workspace_id,
                        "confirmed": true,
                        "reason": reason,
                    }),
                )
            }
            Self::IntelligenceLadderEdit {
                surface,
                reason,
                edit,
            } => {
                plain(surface)?;
                bounded_text(reason, true)?;
                let rung = |model: &str, effort: &str| {
                    bounded_text(model, false)?;
                    bounded_text(effort, false)?;
                    Ok::<_, &'static str>(json!({ "model": model, "effort": effort }))
                };
                let (verb, mut body) = match edit {
                    LadderEdit::SetIntelligenceRungs { intelligence_rungs } => {
                        if intelligence_rungs.len() > MAX_INTELLIGENCE_RUNGS {
                            return Err("A ladder edit names too many rungs.");
                        }
                        let rungs = intelligence_rungs
                            .iter()
                            .map(|r| rung(&r.model, &r.effort))
                            .collect::<Result<Vec<_>, _>>()?;
                        ("rungs", json!({ "rungs": rungs }))
                    }
                    LadderEdit::RemoveModel { model } => {
                        bounded_text(model, false)?;
                        ("remove-model", json!({ "model": model }))
                    }
                    LadderEdit::Reset => ("reset", json!({})),
                    LadderEdit::CopyFromChat => ("copy-from-chat", json!({})),
                    LadderEdit::TurnOn { model, effort } => ("turn-on", rung(model, effort)?),
                    LadderEdit::TurnOff { model, effort } => ("turn-off", rung(model, effort)?),
                    LadderEdit::Sort => ("sort", json!({})),
                    LadderEdit::SetDefault { model, effort } => ("default", rung(model, effort)?),
                };
                body["surface"] = surface.as_str().into();
                body["reason"] = reason.as_str().into();
                with_json(Post, format!("/api/v1/intelligence-ladder/{verb}"), body)
            }
        })
    }
}

/// A subprocess selects names, never URLs, methods or credentials.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingRequest {
    pub via: Option<String>,
    pub to: Option<String>,
    pub operation: WorkspaceOperation,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedOperation {
    pub envelope: OperationEnvelope,
    pub stamp: String,
}

/// The source engine supplies provenance and a unique nonce before signing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationEnvelope {
    pub request: RoutingRequest,
    pub caller_gateway: String,
    pub caller_workspace: String,
    pub caller_thread_id: String,
    pub verdict: String,
    pub nonce: String,
}

impl OperationEnvelope {
    pub fn digest(&self) -> Result<String, &'static str> {
        let operation = self.request.operation.digest()?;
        if !crate::is_plain_target(&self.nonce)
            || self.nonce.len() > 256
            || self
                .request
                .via
                .as_deref()
                .is_some_and(|via| via.is_empty() || via.len() > 256)
        {
            return Err("The nonce or gateway selector is invalid.");
        }
        let discovery = matches!(&self.request.operation, WorkspaceOperation::Read { request }
            if request.kind == ReadKind::WorkspaceTargets);
        match &self.request.to {
            None if discovery => {}
            Some(target)
                if !discovery
                    && target.split('@').count() <= 2
                    && target.split('@').all(crate::is_plain_target) => {}
            _ => return Err("Select a workspace for an operation, or no workspace for discovery."),
        }
        let value = serde_json::json!([operation, self.nonce, self.request.via, self.request.to]);
        let mut bytes = Vec::new();
        canonical_json(&value, &mut bytes)?;
        Ok(crate::hex(&Sha256::digest(bytes)))
    }

    pub fn claim<'a>(&'a self, digest: &'a str) -> WorkspaceOperationClaim<'a> {
        WorkspaceOperationClaim {
            kind: self.request.operation.kind(),
            routing_gateway: self.request.via.as_deref().unwrap_or("local"),
            target_workspace: self.request.to.as_deref().unwrap_or_default(),
            caller_gateway: &self.caller_gateway,
            caller_workspace: &self.caller_workspace,
            caller_thread_id: &self.caller_thread_id,
            arguments_digest: digest,
            verdict: &self.verdict,
        }
    }
}

/// An engine/gateway's attestation of an operation. This is not a device
/// identity or a grant; receivers must authenticate their own current hop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceOperationClaim<'a> {
    pub kind: OperationKind,
    pub routing_gateway: &'a str,
    pub target_workspace: &'a str,
    pub caller_gateway: &'a str,
    pub caller_workspace: &'a str,
    pub caller_thread_id: &'a str,
    pub arguments_digest: &'a str,
    /// Empty for reads and acts; the source engine's unchanged spawn verdict
    /// for spawns.
    pub verdict: &'a str,
}

impl WorkspaceOperationClaim<'_> {
    pub(crate) fn signed_fields(&self) -> (&'static str, Vec<String>) {
        let kind = match self.kind {
            OperationKind::Read => "workspace-read",
            OperationKind::Spawn => "workspace-spawn",
            OperationKind::Act => "workspace-act",
        };
        (
            kind,
            [
                self.routing_gateway,
                self.target_workspace,
                self.caller_gateway,
                self.caller_workspace,
                self.caller_thread_id,
                self.arguments_digest,
                self.verdict,
            ]
            .map(str::to_owned)
            .to_vec(),
        )
    }
}
