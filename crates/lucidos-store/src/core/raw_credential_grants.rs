//! INVARIANT: Only this module writes `raw_credential_grants`, and every write
//! announces via `RawCredentialAccessGranted` / `RawCredentialAccessRevoked`.
//! The agent role reads the table and never writes it (`core::agent_role`).

use std::path::Path;

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::core::credentials::{credential_names_reaching_one, SecretMentions};
use crate::core::CredentialInfo;
use crate::engine::event_bus::{BusEvent, EventEmitter, SystemEvent};
use crate::engine::thread_events::MessageOrigin;

pub use lucidos_events::core::raw_credential_grants::{
    GrantSubject, GrantTarget, RawCredentialGrant,
};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(sqlx::FromRow)]
struct GrantRow {
    id: Uuid,
    oauth_provider: String,
    subject_kind: String,
    app_id: String,
    granted_at: DateTime<Utc>,
}

impl TryFrom<GrantRow> for RawCredentialGrant {
    type Error = BoxError;

    fn try_from(row: GrantRow) -> Result<Self, BoxError> {
        if row.subject_kind != "app" {
            return Err(format!(
                "raw credential grant {} has a malformed {:?} subject",
                row.id, row.subject_kind
            )
            .into());
        }
        Ok(Self {
            id: row.id,
            label: row.oauth_provider.clone(),
            target: GrantTarget::Oauth {
                provider: row.oauth_provider,
            },
            subject: GrantSubject::App { app_id: row.app_id },
            granted_at: row.granted_at,
        })
    }
}

const SELECT_GRANTS: &str = "SELECT id, oauth_provider, subject_kind, app_id, granted_at \
     FROM raw_credential_grants";

/// INVARIANT: The one definition of who put the app under id `$1` and when that
/// changed. Each row is a stored event that removed the app's manifest, or a
/// plugin write that shipped it, whose `owner` is that plugin.
const APP_CHANGES_SQL: &str = "app_changes AS ( \
     SELECT e.sequence, e.created, \
            CASE WHEN e.event_type = 'PluginInstalled' AND e.d->'files' ? m.file \
                 THEN COALESCE(NULLIF(e.d#>>'{manifest,manifest,id}', ''), e.aggregate_id) \
            END AS owner \
     FROM (SELECT 'apps/' || $1 AS dir, 'apps/' || $1 || '/manifest.json' AS file) m \
     CROSS JOIN LATERAL ( \
         SELECT sequence, created, event_type, aggregate_id, payload, \
                COALESCE(payload->'data', payload) AS d \
         FROM events \
         WHERE event_type IN ('AppDeleted', 'DataFileDeleted', 'PluginInstalled', \
                              'PluginUninstalled', 'ChangeReverted') \
     ) e \
     WHERE CASE e.event_type \
         WHEN 'AppDeleted' THEN e.d->>'app_id' = $1 \
         WHEN 'DataFileDeleted' THEN rtrim(e.d->>'path', '/') IN (m.dir, m.file) \
         WHEN 'PluginUninstalled' THEN e.d->'files_deleted' ? m.file \
         WHEN 'PluginInstalled' THEN e.d->'files' ? m.file OR e.d->'files_removed' ? m.file \
         ELSE EXISTS (SELECT 1 FROM changes c \
                      WHERE c.id::text = e.d->>'change_id' AND 'data/' || m.file = ANY(c.files)) \
     END)";

/// INVARIANT: When the app that last held `app_id` stopped being there, by stored
/// events alone. An update by the plugin that owns the app is not an end.
pub async fn app_last_ended(
    pool: &PgPool,
    app_id: &str,
) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "WITH {APP_CHANGES_SQL}, steps AS ( \
             SELECT created, owner, lag(owner) OVER (ORDER BY sequence) AS previous_owner \
             FROM app_changes) \
         SELECT max(created) FROM steps \
         WHERE owner IS NULL OR owner IS DISTINCT FROM previous_owner"
    ))
    .bind(app_id)
    .fetch_one(pool)
    .await
}

pub async fn app_owning_plugin(pool: &PgPool, app_id: &str) -> Result<Option<String>, sqlx::Error> {
    let latest: Option<Option<String>> = sqlx::query_scalar(&format!(
        "WITH {APP_CHANGES_SQL} \
         SELECT owner FROM app_changes ORDER BY sequence DESC LIMIT 1"
    ))
    .bind(app_id)
    .fetch_optional(pool)
    .await?;
    Ok(latest.flatten())
}

pub struct RawCredentialGrantStore;

impl RawCredentialGrantStore {
    pub async fn list(pool: &PgPool) -> Result<Vec<RawCredentialGrant>, BoxError> {
        let rows: Vec<GrantRow> =
            sqlx::query_as(&format!("{SELECT_GRANTS} ORDER BY granted_at, id"))
                .fetch_all(pool)
                .await?;
        rows.into_iter().map(RawCredentialGrant::try_from).collect()
    }

    pub async fn app_allowed(
        pool: &PgPool,
        provider: &str,
        app_id: &str,
    ) -> Result<bool, BoxError> {
        let granted_at: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT granted_at FROM raw_credential_grants \
             WHERE subject_kind = 'app' AND oauth_provider = $1 AND app_id = $2",
        )
        .bind(provider)
        .bind(app_id)
        .fetch_optional(pool)
        .await?;
        let Some(granted_at) = granted_at else {
            return Ok(false);
        };
        Ok(app_last_ended(pool, app_id)
            .await?
            .is_none_or(|ended| ended < granted_at))
    }

    /// INVARIANT: Revokes every grant whose app a stored event has since removed.
    pub async fn revoke_ended(
        pool: &PgPool,
        event_bus: &(impl EventEmitter + ?Sized),
    ) -> Result<Vec<RawCredentialGrant>, BoxError> {
        let mut revoked = Vec::new();
        for grant in Self::list(pool).await? {
            let GrantSubject::App { app_id } = &grant.subject;
            let ended = app_last_ended(pool, app_id).await?;
            if ended.is_some_and(|ended| ended >= grant.granted_at) {
                revoked.extend(Self::revoke(pool, event_bus, grant.id, None).await?);
            }
        }
        Ok(revoked)
    }

    async fn get(pool: &PgPool, id: Uuid) -> Result<Option<RawCredentialGrant>, BoxError> {
        let row: Option<GrantRow> = sqlx::query_as(&format!("{SELECT_GRANTS} WHERE id = $1"))
            .bind(id)
            .fetch_optional(pool)
            .await?;
        row.map(RawCredentialGrant::try_from).transpose()
    }

    /// INVARIANT: The grant counts from `asked_at`, or from now when no card asked.
    /// An app that went after the card was asked is never granted.
    pub async fn grant(
        pool: &PgPool,
        event_bus: &(impl EventEmitter + ?Sized),
        target: &GrantTarget,
        subject: &GrantSubject,
        asked_at: Option<DateTime<Utc>>,
        actor: Option<MessageOrigin>,
    ) -> Result<Option<RawCredentialGrant>, BoxError> {
        let (GrantTarget::Oauth { provider }, GrantSubject::App { app_id }) = (target, subject)
        else {
            return Err(
                "General scripts and commands cannot receive raw credentials. Use lucidos proxy or the engine mailbox broker."
                    .into(),
            );
        };
        let granted_at: DateTime<Utc> =
            sqlx::query_scalar("SELECT COALESCE($1, clock_timestamp())")
                .bind(asked_at)
                .fetch_one(pool)
                .await?;
        Self::revoke_ended(pool, event_bus).await?;
        if app_last_ended(pool, app_id).await? >= Some(granted_at) {
            return Ok(None);
        }
        let actor_json = actor.as_ref().map(serde_json::to_value).transpose()?;
        let id: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO raw_credential_grants \
             (oauth_provider, subject_kind, app_id, actor, granted_at) \
             VALUES ($1, 'app', $2, $3, $4) \
             ON CONFLICT (oauth_provider, app_id) WHERE subject_kind = 'app' DO NOTHING \
             RETURNING id",
        )
        .bind(provider.as_str())
        .bind(app_id.as_str())
        .bind(actor_json)
        .bind(granted_at)
        .fetch_optional(pool)
        .await?;
        let Some(id) = id else {
            return Ok(None);
        };
        let grant = Self::get(pool, id)
            .await?
            .ok_or("the raw credential grant vanished as it was written")?;
        event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::RawCredentialAccessGranted {
                    grant: grant.clone(),
                    actor,
                }),
                "[RawGrant] RawCredentialAccessGranted",
            )
            .await;
        Ok(Some(grant))
    }

    pub async fn revoke(
        pool: &PgPool,
        event_bus: &(impl EventEmitter + ?Sized),
        id: Uuid,
        actor: Option<MessageOrigin>,
    ) -> Result<Option<RawCredentialGrant>, BoxError> {
        let Some(grant) = Self::get(pool, id).await? else {
            return Ok(None);
        };
        let deleted = sqlx::query("DELETE FROM raw_credential_grants WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?
            .rows_affected()
            > 0;
        if !deleted {
            return Ok(None);
        }
        event_bus
            .emit_or_log(
                BusEvent::System(SystemEvent::RawCredentialAccessRevoked {
                    grant: grant.clone(),
                    actor,
                }),
                "[RawGrant] RawCredentialAccessRevoked",
            )
            .await;
        Ok(Some(grant))
    }
}

#[derive(Debug, Clone)]
pub struct NamedTarget {
    pub target: GrantTarget,
    pub label: String,
    pub names: Vec<String>,
}

pub fn named_targets(
    credentials: &[CredentialInfo],
    oauth_providers: &[String],
) -> Vec<NamedTarget> {
    let stored = credential_names_reaching_one(credentials)
        .into_iter()
        .map(|(cred, names)| NamedTarget {
            target: GrantTarget::Credential {
                credential_id: cred.id,
            },
            label: cred.service_name.clone(),
            names,
        });
    let oauth = oauth_providers.iter().map(|provider| NamedTarget {
        target: GrantTarget::Oauth {
            provider: provider.clone(),
        },
        label: provider.clone(),
        names: crate::core::pref_domain::oauth_account_env_names(provider).to_vec(),
    });
    stored.chain(oauth).collect()
}

async fn load_named_targets(pool: &PgPool) -> Result<Vec<NamedTarget>, BoxError> {
    let credentials = crate::core::CredentialStore::list(pool).await?;
    let providers: Vec<String> = sqlx::query_scalar(
        "SELECT provider FROM oauth_accounts ORDER BY provider ASC, created_at ASC",
    )
    .fetch_all(pool)
    .await?;
    Ok(named_targets(&credentials, &providers))
}

pub const INVENTORY_ROOTS: [&str; 4] =
    ["data/scripts", "data/triggers", "data/apps", "data/knowhow"];

const SCRIPT_EXTENSIONS: [&str; 10] = [
    "py", "sh", "bash", "zsh", "js", "mjs", "cjs", "ts", "rb", "pl",
];

const SKIPPED_DIRS: [&str; 4] = ["node_modules", ".git", ".venv", "__pycache__"];

const INVENTORY_MAX_FILES: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RawUse {
    pub path: String,
    pub sha256: String,
    pub target: GrantTarget,
    pub label: String,
    pub names: Vec<String>,
    pub granted: bool,
}

pub fn looked_up_targets<'a>(
    targets: &'a [NamedTarget],
    mentions: &SecretMentions,
) -> Vec<(&'a NamedTarget, Vec<String>)> {
    targets
        .iter()
        .filter_map(|target| {
            let names: Vec<String> = target
                .names
                .iter()
                .filter(|name| mentions.looks_up(name))
                .cloned()
                .collect();
            (!names.is_empty()).then_some((target, names))
        })
        .collect()
}

/// INVARIANT: The record's `c:` / `o:` member for a target, which the approved
/// handshake script receives from the engine rather than reading it raw.
fn inject_member(target: &NamedTarget) -> String {
    match &target.target {
        GrantTarget::Credential { .. } => format!("c:{}", target.label),
        GrantTarget::Oauth { provider } => format!("o:{provider}"),
    }
}

pub async fn inventory(pool: &PgPool, workspace: &Path) -> Result<Vec<RawUse>, BoxError> {
    use crate::core::handshake_approvals;
    let targets = load_named_targets(pool).await?;
    let workspace = workspace.to_path_buf();
    let approvals = handshake_approvals::entries(&workspace);
    let files = tokio::task::spawn_blocking(move || inventory_files(&workspace)).await?;
    let mut uses = Vec::new();
    for (path, abs, bytes) in files {
        let mentions = SecretMentions::of_file(&abs);
        let sha256 = handshake_approvals::content_hash(&bytes);
        let handshake_injects = approvals
            .get(&path)
            .filter(|approval| approval.approves(&bytes))
            .and_then(|approval| approval.injects.as_ref());
        for (target, names) in looked_up_targets(&targets, &mentions) {
            if handshake_injects.is_some_and(|injects| injects.contains(&inject_member(target))) {
                continue;
            }
            uses.push(RawUse {
                granted: false,
                path: path.clone(),
                sha256: sha256.clone(),
                target: target.target.clone(),
                label: target.label.clone(),
                names,
            });
        }
    }
    Ok(uses)
}

pub async fn has_ungranted_raw_use(pool: &PgPool, workspace: &Path) -> Result<bool, BoxError> {
    if inventory(pool, workspace)
        .await?
        .iter()
        .any(|raw| !raw.granted)
    {
        return Ok(true);
    }
    let grants = RawCredentialGrantStore::list(pool).await?;
    let root = workspace.join("data/apps");
    tokio::task::spawn_blocking(move || ungranted_app_token_use(&root, &grants)).await?
}

fn ungranted_app_token_use(root: &Path, grants: &[RawCredentialGrant]) -> Result<bool, BoxError> {
    static CALL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let call = CALL.get_or_init(|| regex::Regex::new(r"\bgetAccessToken\s*\(").unwrap());
    let mut pending = vec![root.to_path_buf()];
    let mut read = 0;
    while let Some(dir) = pending.pop() {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if kind.is_dir() && !name.starts_with('.') && !SKIPPED_DIRS.contains(&name.as_ref()) {
                pending.push(path);
            } else if kind.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| {
                        ["html", "htm", "js", "mjs", "cjs", "ts", "tsx", "jsx"].contains(&ext)
                    })
            {
                read += 1;
                if read > INVENTORY_MAX_FILES {
                    return Ok(true);
                }
                let text = std::fs::read_to_string(&path)?;
                for found in call.find_iter(&text) {
                    let arg = text[found.end()..].trim_start();
                    let Some(quote @ ('\'' | '"')) = arg.chars().next() else {
                        return Ok(true);
                    };
                    let Some((provider, rest)) = arg
                        .strip_prefix(quote)
                        .and_then(|arg| arg.split_once(quote))
                    else {
                        return Ok(true);
                    };
                    if !rest.trim_start().starts_with(')') {
                        return Ok(true);
                    }
                    let app_id = path
                        .strip_prefix(root)?
                        .components()
                        .next()
                        .ok_or("app source has no app id")?
                        .as_os_str()
                        .to_string_lossy();
                    let covered = grants.iter().any(|grant| {
                        matches!(&grant.target, GrantTarget::Oauth { provider: p } if p == provider)
                            && matches!(&grant.subject, GrantSubject::App { app_id: id } if id == app_id.as_ref())
                    });
                    if !covered {
                        return Ok(true);
                    }
                }
            }
        }
    }
    Ok(false)
}

fn inventory_files(workspace: &Path) -> Vec<(String, std::path::PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    let mut pending: Vec<std::path::PathBuf> = INVENTORY_ROOTS
        .iter()
        .map(|root| workspace.join(root))
        .collect();
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if kind.is_dir() {
                if !name.starts_with('.') && !SKIPPED_DIRS.contains(&name.as_ref()) {
                    pending.push(path);
                }
            } else if kind.is_file() && files.len() < INVENTORY_MAX_FILES {
                if let Some(rel) = workspace_relative(workspace, &path) {
                    if let Some(bytes) = read_script(&path) {
                        files.push((rel, path, bytes));
                    }
                }
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

fn read_script(path: &Path) -> Option<Vec<u8>> {
    let known = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| SCRIPT_EXTENSIONS.contains(&ext));
    let bytes = std::fs::read(path).ok()?;
    (known || bytes.starts_with(b"#!")).then_some(bytes)
}

fn workspace_relative(workspace: &Path, path: &Path) -> Option<String> {
    let rel = match path.strip_prefix(workspace) {
        Ok(rel) => rel.to_path_buf(),
        Err(_) => {
            let canonical = workspace.canonicalize().ok()?;
            path.canonicalize()
                .ok()?
                .strip_prefix(&canonical)
                .ok()?
                .to_path_buf()
        }
    };
    Some(rel.to_string_lossy().into_owned())
}

/// INVARIANT: Refuses reserved raw environment lookups using metadata only,
/// never loading a secret or refreshing OAuth. Aliases stay inventory-only so
/// ordinary code using the same words is not blocked.
pub async fn raw_lookup_note(
    pool: &PgPool,
    mentions: &SecretMentions,
) -> Result<Option<String>, BoxError> {
    if !mentions.has_raw_lookup() {
        return Ok(None);
    }
    let targets = load_named_targets(pool).await?;
    let names: Vec<String> = looked_up_targets(&targets, mentions)
        .into_iter()
        .flat_map(|(_, names)| names)
        .collect();
    Ok(Some(format!(
        "Raw credentials are unavailable to scripts and chat commands (raw_credentials_unsupported). {} Use `lucidos proxy --url <url>` for HTTP and the engine mailbox broker for mail. Stored file or command grants cannot enable raw access.",
        names.join(", ")
    )))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn an_inventory_path_keeps_a_backslash_in_a_file_name() {
        let ws = tempfile::tempdir().unwrap();
        let dir = ws.path().join("data/scripts");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(r"auth\x.py"), "print(1)").unwrap();
        let files = inventory_files(ws.path());
        assert_eq!(files[0].0, r"data/scripts/auth\x.py");
    }
}
