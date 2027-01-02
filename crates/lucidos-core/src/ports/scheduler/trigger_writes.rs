//! INVARIANT: Write chokepoint for trigger lifecycle events.
//! Emits each event, then leaves the trigger registry consistent before returning.
//!
//! Sibling of [`crate::engine::trigger_group_writes`]. Previously `trigger_configs`
//! updated only via the async EventBus subscriber, letting a follow-up run race
//! ahead of a pause across HTTP or LLM tool calls. [`TriggerRegistryWriter`] gives
//! read-your-writes across HTTP, LLM tools, plugin resync, and queue overflow.
//!
//! **Emit first, then apply, never the reverse.** A failed emit leaves the
//! registry untouched so state cannot diverge from the log after a restart.
//!
//! **Serialize both steps under `trigger_write_lock`.** `emit` broadcasts before
//! returning. Without the lock, racing writers can interleave emit and apply,
//! leaving an older payload in the registry.
//!
//! Callers pass a [`TriggerWrite`] instead of building `SystemEvent` directly.
//! Only this file constructs `SystemEvent::Trigger*`, enforced by a source scan.

use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::triggers::config::TriggerProgramGrant;
use super::triggers::folder_grant::TriggerFolderGrant;
use super::triggers::registry::materialize_trigger_event;
use super::triggers::TriggerConfig;
use super::TriggerPermissionBridge;
use crate::engine::event_bus::{BusEvent, EventBus, SystemEvent};
use crate::engine::thread_events::input_order::InputPosition;
use crate::engine::thread_events::permission::request::{
    parsed_options, PermissionCardText, RequestCard,
};
use crate::engine::thread_events::permission::{Action, PermissionChoice};
use crate::engine::thread_events::{EventChannel, EventMeta, MessageOrigin, ThreadEvent};
use uuid::Uuid;

pub const PREVIOUS_KEY: &str = "previous";

pub const GRANTS_NEED_A_THREAD: &str = "A trigger grant card posts in the agent thread that asks \
     for it, Home included. Ask from that thread with `folder_grants` or `program_grants` on the \
     trigger create or update call, or with `lucidos ask-permission grant-trigger-folders` or \
     `grant-trigger-programs`.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerWrite {
    Created,
    Updated,
    Deleted,
    /// INVARIANT: Pause. Distinct from an `Updated` carrying `{"paused": true}` only in
    /// provenance; both land on the same registry field. The engine emits this
    /// one from the thread-queue overflow guard and the legacy migration; the
    /// user-facing pause and resume both go through `Updated`.
    ///
    /// There is deliberately no `Enabled` counterpart: nothing emits
    /// `TriggerEnabled` today. The registry still materializes it, because
    /// workspaces created before the split have the event in their log and
    /// replay walks it.
    Disabled,
}

impl TriggerWrite {
    pub fn event_type(self) -> &'static str {
        match self {
            Self::Created => "TriggerCreated",
            Self::Updated => "TriggerUpdated",
            Self::Deleted => "TriggerDeleted",
            Self::Disabled => "TriggerDisabled",
        }
    }

    fn into_event(
        self,
        trigger_id: String,
        payload: Value,
        actor: Option<MessageOrigin>,
    ) -> SystemEvent {
        match self {
            Self::Created => SystemEvent::TriggerCreated {
                trigger_id,
                payload,
                actor,
            },
            Self::Updated => SystemEvent::TriggerUpdated {
                trigger_id,
                payload,
                actor,
            },
            Self::Deleted => SystemEvent::TriggerDeleted {
                trigger_id,
                payload,
                actor,
            },
            Self::Disabled => SystemEvent::TriggerDisabled {
                trigger_id,
                payload,
                actor,
            },
        }
    }
}

pub struct TriggerRegistryWriter<'a> {
    pub event_bus: &'a EventBus,
    pub trigger_configs: &'a RwLock<HashMap<String, TriggerConfig>>,
    pub workspace_path: &'a Path,
    /// INVARIANT: Serializes emit + apply so the registry is written in the order the log
    /// records. See `LucidosEngine::trigger_write_lock` for what goes wrong
    /// without it.
    pub write_lock: &'a tokio::sync::Mutex<()>,
}

#[derive(Serialize, Deserialize)]
pub struct TriggerGrantProposal {
    trigger_id: String,
    definition_digest: String,
    grants: ProposedGrants,
}

#[derive(Serialize, Deserialize)]
enum ProposedGrants {
    Programs(Vec<String>),
    Folders(Vec<TriggerFolderGrant>),
    Named {
        programs: Vec<String>,
        folders: Vec<NamedFolder>,
    },
}

impl TriggerGrantProposal {
    pub fn card(
        &self,
        config: &TriggerConfig,
        caller: Uuid,
        reason: Option<&str>,
        permissions: &dyn TriggerPermissionBridge,
    ) -> RequestCard {
        let programs: &[String] = match &self.grants {
            ProposedGrants::Programs(programs) | ProposedGrants::Named { programs, .. } => programs,
            ProposedGrants::Folders(_) => &[],
        };
        let folders: Vec<String> = match &self.grants {
            ProposedGrants::Programs(_) => Vec::new(),
            ProposedGrants::Folders(folders) => folders
                .iter()
                .map(|grant| grant.folder.to_string_lossy().into_owned())
                .collect(),
            ProposedGrants::Named { folders, .. } => folders
                .iter()
                .map(|folder| {
                    let resolved = folder.grant.folder.to_string_lossy();
                    if resolved == folder.requested.as_str() {
                        folder.requested.clone()
                    } else {
                        format!("{} \u{2192} {resolved}", folder.requested)
                    }
                })
                .collect(),
        };
        let name = permissions.one_line(&config.name);
        let text = match (programs.is_empty(), folders.is_empty()) {
            (false, true) => {
                PermissionCardText::new(&format!("Let \u{201c}{name}\u{201d} run these programs?"))
                    .items(programs)
            }
            (true, false) => PermissionCardText::new(&format!(
                "Let \u{201c}{name}\u{201d} write in these folders?"
            ))
            .items(&folders),
            _ => PermissionCardText::new(&format!(
                "Let \u{201c}{name}\u{201d} run these programs and write in these folders?"
            ))
            .paragraph("Programs:")
            .items(programs)
            .paragraph("Folders:")
            .items(&folders),
        };
        let question = text.finish(reason);
        let action = if matches!(&self.grants, ProposedGrants::Programs(_))
            || matches!(&self.grants, ProposedGrants::Named { folders, .. } if folders.is_empty())
        {
            Action::GrantTriggerPrograms
        } else {
            Action::GrantTriggerFolders
        };
        let mut options = permissions.menu_options(
            action,
            caller,
            "Save nothing. The trigger keeps its grants, and a later card may ask again.",
        );
        for option in &mut options {
            match option.choice {
                PermissionChoice::Grant { .. } => {
                    option.description =
                        "Save the listed access for future runs of this trigger.".into();
                }
                PermissionChoice::RefuseStanding => {
                    option.description = "Deny the listed access for this trigger only. A run \
                                          that needs it ends at once, without a card."
                        .into();
                }
                _ => {}
            }
        }
        RequestCard {
            question,
            header: "Permission",
            action,
            breadth: Some(serde_json::to_string(self).expect("trigger grants are JSON strings")),
            options,
            batch: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerGrantDecision {
    Allow,
    Deny,
}

fn deny_payload(config: &TriggerConfig, next: &TriggerConfig) -> Value {
    serde_json::json!({
        "trigger_id": config.id,
        "program_grants": next.program_grants,
        "folder_grants": next.folder_grants,
        "program_denies": next.program_denies,
        "folder_denies": next.folder_denies,
        PREVIOUS_KEY: config.to_created_payload(),
    })
}

/// INVARIANT: Additions named by a caller. They stay separate from the durable grant lists
/// until the owner approves the resulting card.
#[derive(Default, Deserialize)]
pub struct RequestedTriggerGrants {
    #[serde(default)]
    pub folder_grants: Vec<String>,
    #[serde(default)]
    pub program_grants: Vec<String>,
    #[serde(default)]
    pub wake_on_grant_answer: bool,
}

pub fn trigger_grant_answer_notice(wakes_thread: bool) -> &'static str {
    if wakes_thread {
        "Trigger grants await the owner's answer in this thread. Answering starts a new turn."
    } else {
        "Trigger grants await the owner's answer in this thread. Answering records the choice without starting a new turn."
    }
}

impl RequestedTriggerGrants {
    pub fn is_empty(&self) -> bool {
        self.folder_grants.is_empty() && self.program_grants.is_empty()
    }
}

#[derive(Serialize, Deserialize)]
struct NamedFolder {
    requested: String,
    grant: TriggerFolderGrant,
}

fn displayable_path(path: &str) -> bool {
    !path.chars().any(|ch| {
        ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

fn named_folder(path: &str, workspace: &Path) -> Result<TriggerFolderGrant, String> {
    let folder = Path::new(path);
    if !folder.is_absolute()
        || folder.components().any(|part| part == Component::ParentDir)
        || folder.parent().is_none()
    {
        return Err(format!(
            "Use an absolute folder path without '..', other than '/': {path:?}"
        ));
    }
    if !displayable_path(path) {
        return Err(format!(
            "The folder cannot be displayed on the permission card: {path:?}"
        ));
    }
    let canonical = folder
        .canonicalize()
        .map_err(|_| format!("Folder does not exist: {path:?}"))?;
    let home = std::env::home_dir();
    if canonical.parent().is_none()
        || home.as_ref().is_some_and(|home| {
            folder == home || home.canonicalize().is_ok_and(|home| canonical == home)
        })
    {
        return Err(format!(
            "The root and home folders cannot be granted: {path:?}"
        ));
    }
    if !canonical.to_str().is_some_and(displayable_path) {
        return Err(format!(
            "The resolved folder cannot be displayed on the permission card: {path:?}"
        ));
    }
    TriggerFolderGrant::inspect(&canonical, workspace)
        .filter(|grant| grant.folder == canonical)
        .ok_or_else(|| format!("This folder cannot be granted: {path:?}"))
}

fn program_pattern(program: &str) -> String {
    if program == "Python" {
        program.into()
    } else {
        format!("Bash({program}:*)")
    }
}

impl TriggerRegistryWriter<'_> {
    pub async fn propose_grants(
        &self,
        config: &TriggerConfig,
        action: Action,
        permissions: &dyn TriggerPermissionBridge,
    ) -> Result<Option<TriggerGrantProposal>, Box<dyn std::error::Error + Send + Sync>> {
        let definition_digest = config.definition_digest();
        let pool = self.event_bus.pool();
        let grants = match action {
            Action::GrantTriggerPrograms => {
                use lucidos_events::llm::tool_names::{
                    RUN_BASH, RUN_BASH_BACKGROUND, RUN_PYTHON, RUN_PYTHON_BACKGROUND,
                };
                let calls: Vec<(String, Value)> = sqlx::query_as(
                    "SELECT DISTINCT call.payload->>'name', call.payload->'args'
                       FROM events run
                       JOIN events call ON call.thread_id = run.thread_id
                                       AND call.event_type = 'ToolCalled'
                                       AND call.payload->>'request_event_id' = run.id::text
                       JOIN events result ON result.thread_id = call.thread_id
                                         AND result.event_type = 'ToolResult'
                                         AND result.payload->>'tool_called_event_id' = call.id::text
                      WHERE run.event_type = 'TriggerStarted'
                        AND run.payload->>'trigger_id' = $1
                        AND call.payload->>'name' = ANY($2)
                        AND call.payload->'args' IS NOT NULL
                        AND result.payload->'success' = 'true'::jsonb",
                )
                .bind(&config.id)
                .bind(
                    &[
                        RUN_BASH,
                        RUN_BASH_BACKGROUND,
                        RUN_PYTHON,
                        RUN_PYTHON_BACKGROUND,
                    ][..],
                )
                .fetch_all(pool)
                .await?;
                let mut patterns = BTreeSet::new();
                for (tool, args) in calls {
                    if let Some(pattern) = permissions.extract_unsettled_trigger_program_pattern(
                        &tool,
                        &args,
                        self.workspace_path,
                    ) {
                        if !config
                            .program_grants
                            .iter()
                            .any(|grant| grant.legacy.is_none() && grant.pattern == pattern)
                        {
                            patterns.insert(pattern);
                        }
                    }
                }
                if patterns.is_empty() {
                    return Ok(None);
                }
                ProposedGrants::Programs(patterns.into_iter().collect())
            }
            Action::GrantTriggerFolders => {
                let recorded: Vec<sqlx::types::Json<TriggerFolderGrant>> = sqlx::query_scalar(
                    "SELECT DISTINCT item->'grant'
                       FROM events
                       CROSS JOIN LATERAL jsonb_array_elements(
                           payload #> '{permission_request,batch,items}') AS item
                      WHERE event_type IN ('UserQuestionAsked', 'UserQuestionQueued')
                        AND payload #>> '{permission_request,action}' = 'run-batch'
                        AND payload #>> '{permission_request,prepared}' IS NULL
                        AND item->>'kind' = 'trigger_folder_grant'
                        AND item->>'trigger_id' = $1
                        AND item->>'definition_digest' = $2
                        AND COALESCE(item->>'run_thread_id', item->>'failed_thread_id') = thread_id::text
                      ORDER BY item->'grant'",
                )
                .bind(&config.id)
                .bind(&definition_digest)
                .fetch_all(pool)
                .await?;
                let mut grants: Vec<TriggerFolderGrant> = Vec::new();
                for grant in recorded.into_iter().map(|grant| grant.0) {
                    let Some(live) = self.resolve_live_folder_grant(&grant) else {
                        continue;
                    };
                    if !live.would_downgrade(&config.folder_grants)
                        && !config
                            .folder_grants
                            .iter()
                            .any(|held| held.matches_live(&live))
                        && !grants.contains(&live)
                    {
                        grants.push(live);
                    }
                }
                if grants.is_empty() {
                    return Ok(None);
                }
                ProposedGrants::Folders(grants)
            }
            _ => return Ok(None),
        };
        Ok(Some(TriggerGrantProposal {
            trigger_id: config.id.clone(),
            definition_digest,
            grants,
        }))
    }

    fn resolve_live_folder_grant(&self, grant: &TriggerFolderGrant) -> Option<TriggerFolderGrant> {
        let live = grant
            .folder
            .to_str()
            .and_then(|path| named_folder(path, self.workspace_path).ok())?;
        grant.matches_live(&live).then_some(live)
    }

    pub fn propose_named_grants(
        &self,
        config: &TriggerConfig,
        requested: RequestedTriggerGrants,
        permissions: &dyn TriggerPermissionBridge,
    ) -> Result<Option<TriggerGrantProposal>, String> {
        let mut folders: Vec<NamedFolder> = Vec::new();
        for requested in requested.folder_grants {
            let grant = named_folder(&requested, self.workspace_path)?;
            if grant.would_downgrade(&config.folder_grants) {
                return Err(format!(
                    "Cannot replace a volume-bound folder grant for {} without a live volume ID",
                    grant.folder.display()
                ));
            }
            if !config
                .folder_grants
                .iter()
                .any(|held| held.matches_live(&grant))
                && !folders.iter().any(|entry| entry.requested == requested)
            {
                folders.push(NamedFolder { requested, grant });
            }
        }
        let mut programs = BTreeSet::new();
        for program in requested.program_grants {
            if program.is_empty()
                || program.starts_with('-')
                || matches!(program.as_str(), "." | "..")
                || permissions.grants_nothing_by_name(&program)
                || !program
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || b"._-+".contains(&ch))
            {
                return Err(format!(
                    "Name one program, without arguments or wildcards: {program:?}"
                ));
            }
            let pattern = program_pattern(&program);
            if !config
                .program_grants
                .iter()
                .any(|grant| grant.legacy.is_none() && grant.pattern == pattern)
            {
                programs.insert(program);
            }
        }
        if folders.is_empty() && programs.is_empty() {
            return Ok(None);
        }
        Ok(Some(TriggerGrantProposal {
            trigger_id: config.id.clone(),
            definition_digest: config.definition_digest(),
            grants: ProposedGrants::Named {
                programs: programs.into_iter().collect(),
                folders,
            },
        }))
    }

    pub async fn grant_card_channel(
        &self,
        thread_id: Uuid,
    ) -> Result<Option<EventChannel>, sqlx::Error> {
        let source: Option<String> =
            sqlx::query_scalar("SELECT source FROM thread_summaries WHERE thread_id = $1")
                .bind(thread_id)
                .fetch_optional(self.event_bus.pool())
                .await?;
        Ok(source
            .map(|source| EventChannel::from_thread_source(&source).unwrap_or(EventChannel::Chat)))
    }

    pub async fn record_coding_agent_grant_answer(
        &self,
        trigger_id: String,
        definition_digest: String,
        thread_id: Uuid,
        answer: (ThreadEvent, EventMeta),
        placement: Option<(Option<InputPosition>, Option<i64>)>,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        if !matches!(answer.1.actor, Some(MessageOrigin::Device { .. })) {
            return Ok(false);
        }
        let _guard = self.write_lock.lock().await;
        let config = self
            .trigger_configs
            .read()
            .unwrap()
            .get(&trigger_id)
            .cloned();
        let Some(config) = config.filter(|config| config.definition_digest() == definition_digest)
        else {
            return Ok(false);
        };
        let payload = serde_json::json!({
            "trigger_id": config.id,
            "coding_agent_grant": true,
            PREVIOUS_KEY: config.to_created_payload(),
        });
        self.record_grant_update(&config.id, thread_id, answer, placement, payload)
            .await
    }

    pub async fn record_grant_answer(
        &self,
        proposal: TriggerGrantProposal,
        decision: TriggerGrantDecision,
        thread_id: Uuid,
        answer: (ThreadEvent, EventMeta),
        placement: Option<(Option<InputPosition>, Option<i64>)>,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let (answer, meta) = answer;
        if !matches!(meta.actor, Some(MessageOrigin::Device { .. })) {
            return Ok(false);
        }
        let _guard = self.write_lock.lock().await;
        let config = self
            .trigger_configs
            .read()
            .unwrap()
            .get(&proposal.trigger_id)
            .cloned();
        // INVARIANT: A deny only takes power away, so a changed definition refuses only a grant.
        let Some(config) = config.filter(|config| {
            matches!(decision, TriggerGrantDecision::Deny)
                || config.definition_digest() == proposal.definition_digest
        }) else {
            return Ok(false);
        };
        let (programs, folders) = match proposal.grants {
            ProposedGrants::Programs(programs) => (programs, Vec::new()),
            ProposedGrants::Folders(folders) => {
                let mut grants = Vec::with_capacity(folders.len());
                for grant in folders {
                    let Some(live) = self.resolve_live_folder_grant(&grant) else {
                        return Ok(false);
                    };
                    grants.push(live);
                }
                (Vec::new(), grants)
            }
            ProposedGrants::Named { programs, folders } => {
                let mut grants = Vec::with_capacity(folders.len());
                for folder in folders {
                    let Ok(live) = named_folder(&folder.requested, self.workspace_path) else {
                        return Ok(false);
                    };
                    if !folder.grant.matches_live(&live) {
                        return Ok(false);
                    }
                    grants.push(live);
                }
                (
                    programs
                        .iter()
                        .map(|program| program_pattern(program))
                        .collect(),
                    grants,
                )
            }
        };
        let mut next = config.clone();
        let payload = match decision {
            TriggerGrantDecision::Deny => {
                let folders: Vec<_> = folders.into_iter().map(|grant| grant.folder).collect();
                next.deny(&programs, &folders);
                deny_payload(&config, &next)
            }
            TriggerGrantDecision::Allow => {
                for pattern in programs {
                    let grant = TriggerProgramGrant {
                        pattern,
                        legacy: None,
                    };
                    if !next.program_grants.contains(&grant) {
                        next.program_grants.push(grant);
                    }
                }
                if !merge_folder_grants(&mut next.folder_grants, folders) {
                    return Ok(false);
                }
                serde_json::json!({
                    "trigger_id": config.id, "program_grants": next.program_grants,
                    "folder_grants": next.folder_grants, PREVIOUS_KEY: config.to_created_payload(),
                })
            }
        };
        self.record_grant_update(&config.id, thread_id, (answer, meta), placement, payload)
            .await
    }

    async fn record_grant_update(
        &self,
        trigger_id: &str,
        thread_id: Uuid,
        answer: (ThreadEvent, EventMeta),
        placement: Option<(Option<InputPosition>, Option<i64>)>,
        payload: Value,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let (answer, meta) = answer;
        let write = TriggerWrite::Updated;
        let update = write.into_event(trigger_id.to_owned(), payload.clone(), meta.actor.clone());
        if !self
            .event_bus
            .emit_question_with_trigger_write(thread_id, answer, meta, placement, update)
            .await?
        {
            return Ok(false);
        }
        self.apply(write, trigger_id, &payload);
        Ok(true)
    }

    pub async fn deny(
        &self,
        trigger_id: &str,
        programs: &[String],
        folders: &[std::path::PathBuf],
        actor: Option<MessageOrigin>,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        if !matches!(actor, Some(MessageOrigin::Device { .. })) {
            return Ok(false);
        }
        let _guard = self.write_lock.lock().await;
        let payload = {
            let configs = self.trigger_configs.read().unwrap();
            let Some(config) = configs.get(trigger_id) else {
                return Ok(false);
            };
            let mut next = config.clone();
            next.deny(programs, folders);
            if next.program_denies == config.program_denies
                && next.folder_denies == config.folder_denies
            {
                return Ok(true);
            }
            deny_payload(config, &next)
        };
        self.emit_then_apply(TriggerWrite::Updated, trigger_id, payload, actor)
            .await?;
        Ok(true)
    }

    pub async fn append_program_grant(
        &self,
        trigger_id: &str,
        definition_digest: &str,
        grant: TriggerProgramGrant,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        self.append_program_grants(trigger_id, definition_digest, vec![grant], actor)
            .await
    }

    pub async fn append_program_grants(
        &self,
        trigger_id: &str,
        definition_digest: &str,
        proposed: Vec<TriggerProgramGrant>,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        if proposed.is_empty()
            || proposed.iter().any(|grant| grant.legacy.is_some())
            || !matches!(actor, Some(MessageOrigin::Device { .. }))
        {
            return Ok(false);
        }
        let _guard = self.write_lock.lock().await;
        let grants = {
            let configs = self.trigger_configs.read().unwrap();
            let Some(config) = configs.get(trigger_id) else {
                return Ok(false);
            };
            if config.definition_digest() != definition_digest {
                return Ok(false);
            }
            let mut grants = config.program_grants.clone();
            for grant in proposed {
                if !grants.contains(&grant) {
                    grants.push(grant);
                }
            }
            if grants == config.program_grants {
                return Ok(true);
            }
            grants
        };
        let payload = serde_json::json!({ "trigger_id": trigger_id, "program_grants": grants });
        self.emit_then_apply(TriggerWrite::Updated, trigger_id, payload, actor)
            .await?;
        Ok(true)
    }

    /// INVARIANT: Write the owner's pick as this trigger's model, and nothing else. A
    /// trigger whose definition changed since its card was raised is left alone.
    pub async fn switch_model(
        &self,
        trigger_id: &str,
        definition_digest: &str,
        pick: &crate::engine::thread_events::permission::batch::TriggerModelPick,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        if !matches!(actor, Some(MessageOrigin::Device { .. })) {
            return Ok(false);
        }
        let _guard = self.write_lock.lock().await;
        {
            let configs = self.trigger_configs.read().unwrap();
            let Some(config) = configs.get(trigger_id) else {
                return Ok(false);
            };
            if config.definition_digest() != definition_digest {
                return Ok(false);
            }
        }
        let payload = serde_json::json!({
            "trigger_id": trigger_id,
            "model": pick.model,
            "provider": pick.provider.as_str(),
            "reasoning_effort": pick.reasoning_effort,
        });
        self.emit_then_apply(TriggerWrite::Updated, trigger_id, payload, actor)
            .await?;
        Ok(true)
    }

    pub async fn append_folder_grant(
        &self,
        trigger_id: &str,
        definition_digest: &str,
        grant: &TriggerFolderGrant,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        self.append_folder_grants(trigger_id, definition_digest, vec![grant.clone()], actor)
            .await
    }

    async fn append_folder_grants(
        &self,
        trigger_id: &str,
        definition_digest: &str,
        proposed: Vec<TriggerFolderGrant>,
        actor: Option<MessageOrigin>,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        if proposed.is_empty() || !matches!(actor, Some(MessageOrigin::Device { .. })) {
            return Ok(false);
        }
        let _guard = self.write_lock.lock().await;
        let grants = {
            let configs = self.trigger_configs.read().unwrap();
            let Some(config) = configs.get(trigger_id) else {
                return Ok(false);
            };
            if config.definition_digest() != definition_digest {
                return Ok(false);
            }
            let mut resolved = Vec::with_capacity(proposed.len());
            for grant in proposed {
                let Some(live) = TriggerFolderGrant::inspect(&grant.folder, self.workspace_path)
                    .filter(|live| grant.matches_live(live))
                else {
                    return Ok(false);
                };
                resolved.push(live);
            }
            let mut grants = config.folder_grants.clone();
            if !merge_folder_grants(&mut grants, resolved) {
                return Ok(false);
            }
            if grants == config.folder_grants {
                return Ok(true);
            }
            grants
        };
        let payload = serde_json::json!({ "trigger_id": trigger_id, "folder_grants": grants });
        self.emit_then_apply(TriggerWrite::Updated, trigger_id, payload, actor)
            .await?;
        Ok(true)
    }

    /// INVARIANT: Mint this trigger's slug and write it, both under the one guard.
    ///
    /// The slug is the `data/triggers/<slug>/` directory segment, so two
    /// triggers must never share one. Minting it outside the lock does not
    /// guarantee that: two creates of the same name can both read the taken
    /// set before either has emitted, and both then mint the same slug.
    ///
    /// `payload` arrives WITHOUT a slug. An explicit one from the caller is
    /// already in it and is left alone, since the caller named the directory
    /// they mean to write to.
    pub async fn write_created_minting_slug(
        &self,
        trigger_id: &str,
        mut payload: Value,
        name: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let _guard = self.write_lock.lock().await;
        self.mint_slug(trigger_id, &mut payload, name);
        self.emit_then_apply(TriggerWrite::Created, trigger_id, payload, actor)
            .await
    }

    /// INVARIANT: Emit a trigger lifecycle event and materialize it into the registry
    /// before returning, so the caller's next read observes its own write.
    ///
    /// A failed emit propagates and applies nothing. Arms no cron job: that
    /// stays with the scheduler's subscriber, which owns `tracked_tasks` and
    /// reacts to the same broadcast.
    pub async fn write(
        &self,
        write: TriggerWrite,
        trigger_id: &str,
        payload: Value,
        actor: Option<MessageOrigin>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        // INVARIANT: Hold across both steps because `emit` broadcasts before returning.
        // Without this lock, preemption can apply an older payload over a newer one.
        let _guard = self.write_lock.lock().await;
        self.emit_then_apply(write, trigger_id, payload, actor)
            .await
    }

    pub async fn write_if(
        &self,
        write: TriggerWrite,
        trigger_id: &str,
        mut payload: Value,
        actor: Option<MessageOrigin>,
        applies: impl FnOnce(Option<&TriggerConfig>, &Value) -> bool,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let _guard = self.write_lock.lock().await;
        {
            let configs = self.trigger_configs.read().unwrap();
            if !applies(configs.get(trigger_id), &payload) {
                return Ok(false);
            }
            if write == TriggerWrite::Created {
                let taken: std::collections::HashSet<String> =
                    configs.values().map(|c| c.slug.clone()).collect();
                let slug = payload.get("slug").and_then(Value::as_str);
                if slug.is_some_and(|slug| taken.contains(slug)) {
                    let name = payload["name"].as_str().unwrap_or(trigger_id).to_string();
                    payload["slug"] = Value::String(super::triggers::mint_unique_trigger_slug(
                        &name, trigger_id, &taken,
                    ));
                }
            }
        }
        self.emit_then_apply(write, trigger_id, payload, actor)
            .await?;
        Ok(true)
    }

    /// INVARIANT: Save a creation or edit and publish its grant card before the scheduler
    /// sees the new definition. The payload never carries requested grants.
    #[allow(clippy::too_many_arguments)]
    pub async fn write_with_requested_grants(
        &self,
        write: TriggerWrite,
        trigger_id: &str,
        mut payload: Value,
        actor: Option<MessageOrigin>,
        requested: RequestedTriggerGrants,
        host: Option<Uuid>,
        permissions: &dyn TriggerPermissionBridge,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let _guard = self.write_lock.lock().await;
        if write == TriggerWrite::Created {
            let name = payload["name"].as_str().unwrap_or(trigger_id).to_owned();
            self.mint_slug(trigger_id, &mut payload, &name);
        }
        self.prepare_payload(write, trigger_id, &mut payload, actor.as_ref());
        if !requested.is_empty() {
            let next = match write {
                TriggerWrite::Created => TriggerConfig::from_created_payload(&payload)?,
                TriggerWrite::Updated => {
                    let mut next = self
                        .trigger_configs
                        .read()
                        .unwrap()
                        .get(trigger_id)
                        .cloned()
                        .ok_or("Trigger not found")?;
                    next.apply_update(&payload);
                    next
                }
                _ => return Err("A trigger grant requires a create or update".into()),
            };
            let wakes_thread = requested.wake_on_grant_answer;
            if let Some(proposal) = self.propose_named_grants(&next, requested, permissions)? {
                let caller = host.ok_or(GRANTS_NEED_A_THREAD)?;
                let channel = self
                    .grant_card_channel(caller)
                    .await?
                    .ok_or(GRANTS_NEED_A_THREAD)?;
                let (words, mut request) =
                    proposal.card(&next, caller, None, permissions).into_parts();
                request.wakes_thread = wakes_thread;
                let question = ThreadEvent::UserQuestionAsked {
                    tool_use_id: format!(
                        "{}{}",
                        crate::engine::thread_events::permission::request::CARD_ID_PREFIX,
                        Uuid::new_v4()
                    ),
                    batch: None,
                    cc_session_id: String::new(),
                    options: parsed_options(&words),
                    question: words.question,
                    worktree_path: None,
                    multi_select: false,
                    owner_approval: None,
                    permission_request: Some(request),
                    prepared_card: None,
                    hook_input: None,
                };
                let meta = EventMeta {
                    channel: Some(channel),
                    ..EventMeta::NONE
                };
                let event = write.into_event(trigger_id.to_string(), payload.clone(), actor);
                if !self
                    .event_bus
                    .emit_question_with_trigger_write(caller, question, meta, None, event)
                    .await?
                {
                    return Err("The trigger grant card could not be recorded.".into());
                }
                self.apply(write, trigger_id, &payload);
                return Ok(true);
            }
        }
        let event = write.into_event(trigger_id.to_string(), payload.clone(), actor);
        self.event_bus.emit(BusEvent::System(event)).await?;
        self.apply(write, trigger_id, &payload);
        Ok(false)
    }

    fn mint_slug(&self, trigger_id: &str, payload: &mut Value, name: &str) {
        if payload.get("slug").and_then(Value::as_str).is_none() {
            let taken = self
                .trigger_configs
                .read()
                .unwrap()
                .values()
                .map(|c| c.slug.clone())
                .collect();
            let slug = super::triggers::mint_unique_trigger_slug(name, trigger_id, &taken);
            payload["slug"] = Value::String(slug);
        }
    }

    fn prepare_payload(
        &self,
        write: TriggerWrite,
        trigger_id: &str,
        payload: &mut Value,
        actor: Option<&MessageOrigin>,
    ) {
        if matches!(write, TriggerWrite::Updated | TriggerWrite::Deleted) {
            let configs = self.trigger_configs.read().unwrap();
            if let Some(previous) = configs.get(trigger_id) {
                if write == TriggerWrite::Updated
                    && !matches!(actor, Some(MessageOrigin::Device { .. }))
                    && (!previous.program_grants.is_empty() || !previous.folder_grants.is_empty())
                {
                    let mut next = previous.clone();
                    next.apply_update(payload);
                    if previous.unowned_edit_clears_grants(&next) {
                        // INVARIANT: A grant may have arrived after the caller read the
                        // trigger. Check again under this writer's lock.
                        TriggerConfig::clear_grants_in(payload);
                    }
                }
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert(PREVIOUS_KEY.to_string(), previous.to_created_payload());
                }
            }
        }
    }

    fn apply(&self, write: TriggerWrite, trigger_id: &str, payload: &Value) {
        materialize_trigger_event(
            self.trigger_configs,
            self.workspace_path,
            write.event_type(),
            trigger_id,
            payload,
        );
    }

    /// INVARIANT: The caller holds the trigger write lock across emission and apply.
    async fn emit_then_apply(
        &self,
        write: TriggerWrite,
        trigger_id: &str,
        mut payload: Value,
        actor: Option<MessageOrigin>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.prepare_payload(write, trigger_id, &mut payload, actor.as_ref());
        let event = write.into_event(trigger_id.to_string(), payload.clone(), actor);
        self.event_bus.emit(BusEvent::System(event)).await?;
        self.apply(write, trigger_id, &payload);
        Ok(())
    }

    pub async fn write_or_log(
        &self,
        write: TriggerWrite,
        trigger_id: &str,
        payload: Value,
        actor: Option<MessageOrigin>,
        module: &str,
    ) {
        if let Err(e) = self.write(write, trigger_id, payload, actor).await {
            crate::log_legacy!(
                "[EventBus] {} {} emit failed: {}",
                module,
                write.event_type(),
                e
            );
        }
    }
}

fn merge_folder_grants(
    grants: &mut Vec<TriggerFolderGrant>,
    incoming: Vec<TriggerFolderGrant>,
) -> bool {
    let mut merged = grants.clone();
    for grant in incoming {
        if grant.would_downgrade(&merged) {
            return false;
        }
        if !merged.contains(&grant) {
            merged.retain(|held| held.folder != grant.folder);
            merged.push(grant);
        }
    }
    *grants = merged;
    true
}

#[cfg(test)]
mod tests {
    use super::super::triggers::registry::TRIGGER_LIFECYCLE_EVENTS;
    use super::*;

    const ALL_WRITES: [TriggerWrite; 4] = [
        TriggerWrite::Created,
        TriggerWrite::Updated,
        TriggerWrite::Deleted,
        TriggerWrite::Disabled,
    ];

    #[test]
    fn every_write_names_an_event_the_registry_applies() {
        let named: Vec<&str> = ALL_WRITES.iter().map(|k| k.event_type()).collect();
        for kind in ALL_WRITES {
            assert!(
                TRIGGER_LIFECYCLE_EVENTS.contains(&kind.event_type()),
                "{:?} names {}, which the registry ignores",
                kind,
                kind.event_type()
            );
        }
        let unwritten: Vec<&str> = TRIGGER_LIFECYCLE_EVENTS
            .into_iter()
            .filter(|e| !named.contains(e))
            .collect();
        assert_eq!(
            unwritten,
            vec!["TriggerEnabled"],
            "a lifecycle event with no TriggerWrite can only be reached by replay; \
             add a variant if something now writes it"
        );
    }

    #[test]
    fn a_write_builds_the_event_it_names() {
        for kind in ALL_WRITES {
            let event = kind.into_event(
                "t-1".to_string(),
                serde_json::json!({ "trigger_id": "t-1" }),
                None,
            );
            assert_eq!(event.event_type(), kind.event_type());
            assert_eq!(event.aggregate_id(), "t-1");
        }
    }

    #[tokio::test]
    async fn trigger_program_grants_require_an_owner_and_clear_on_an_unowned_edit() {
        use super::super::triggers::config::TriggerProgramGrant;
        use crate::test_support::{setup_test_db, teardown_test_db};

        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let workspace = tempfile::tempdir().unwrap();
        let configs = RwLock::new(HashMap::new());
        let lock = tokio::sync::Mutex::new(());
        let writer = TriggerRegistryWriter {
            event_bus: &bus,
            trigger_configs: &configs,
            workspace_path: workspace.path(),
            write_lock: &lock,
        };
        writer
            .write(
                TriggerWrite::Created,
                "t",
                serde_json::json!({
                    "trigger_id": "t", "name": "Trigger", "schedule": ["0 0 2 * * *"],
                    "timezone": "UTC", "run": { "type": "intent", "intent": "Original" }
                }),
                None,
            )
            .await
            .unwrap();
        let digest = configs.read().unwrap()["t"].definition_digest();
        let grant = TriggerProgramGrant {
            pattern: "Python".into(),
            legacy: None,
        };
        assert!(!writer
            .append_program_grant("t", &digest, grant.clone(), None)
            .await
            .unwrap());

        let owner = Some(MessageOrigin::Device {
            device_id: "test-device".into(),
        });
        for _ in 0..2 {
            assert!(writer
                .append_program_grant("t", &digest, grant.clone(), owner.clone())
                .await
                .unwrap());
        }
        assert_eq!(
            configs.read().unwrap()["t"].program_grants.as_slice(),
            std::slice::from_ref(&grant)
        );
        writer
            .write(
                TriggerWrite::Updated,
                "t",
                serde_json::json!({
                    "trigger_id": "t", "run": { "type": "intent", "intent": "Different" }
                }),
                None,
            )
            .await
            .unwrap();
        assert!(configs.read().unwrap()["t"].program_grants.is_empty());
        assert!(!writer
            .append_program_grant("t", &digest, grant, owner)
            .await
            .unwrap());

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[tokio::test]
    async fn legacy_folder_grant_cards_upgrade_and_never_downgrade_volume_bound_grants() {
        use crate::engine::thread_events::AnswerKind;
        use crate::test_support::{setup_test_db, teardown_test_db};

        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let configs = RwLock::new(HashMap::new());
        let lock = tokio::sync::Mutex::new(());
        let writer = TriggerRegistryWriter {
            event_bus: &bus,
            trigger_configs: &configs,
            workspace_path: workspace.path(),
            write_lock: &lock,
        };
        writer
            .write(
                TriggerWrite::Created,
                "t",
                serde_json::json!({
                    "trigger_id": "t", "name": "Trigger", "schedule": ["0 0 2 * * *"],
                    "timezone": "UTC", "run": { "type": "intent", "intent": "Original" }
                }),
                None,
            )
            .await
            .unwrap();
        let digest = configs.read().unwrap()["t"].definition_digest();
        let live = TriggerFolderGrant::inspect(outside.path(), workspace.path()).unwrap();
        let mut legacy_json = serde_json::to_value(&live).unwrap();
        legacy_json.as_object_mut().unwrap().remove("volume_id");
        let legacy: TriggerFolderGrant = serde_json::from_value(legacy_json).unwrap();
        let owner = Some(MessageOrigin::Device {
            device_id: "test-device".into(),
        });
        let thread_id = Uuid::new_v4();
        let answer = |tool_use_id: &str| {
            (
                ThreadEvent::UserQuestionAnswered {
                    compose: None,
                    tool_use_id: tool_use_id.into(),
                    answer: AnswerKind::Selected {
                        option_id: "allow".into(),
                    },
                    quiet: false,
                },
                EventMeta {
                    actor: owner.clone(),
                    ..EventMeta::NONE
                },
            )
        };

        // Pre-upgrade Named card (volume_id: None) is accepted and persisted as the live grant.
        let named_proposal = TriggerGrantProposal {
            trigger_id: "t".into(),
            definition_digest: digest.clone(),
            grants: ProposedGrants::Named {
                programs: Vec::new(),
                folders: vec![NamedFolder {
                    requested: live.folder.to_string_lossy().into_owned(),
                    grant: legacy.clone(),
                }],
            },
        };
        assert!(writer
            .record_grant_answer(
                named_proposal,
                TriggerGrantDecision::Allow,
                thread_id,
                answer("named-1"),
                None,
            )
            .await
            .unwrap());
        assert_eq!(
            configs.read().unwrap()["t"].folder_grants,
            vec![live.clone()]
        );

        // Answering a pending legacy Folders card afterwards preserves the volume-bound grant.
        let folders_proposal = TriggerGrantProposal {
            trigger_id: "t".into(),
            definition_digest: digest.clone(),
            grants: ProposedGrants::Folders(vec![legacy.clone()]),
        };
        assert!(writer
            .record_grant_answer(
                folders_proposal,
                TriggerGrantDecision::Allow,
                thread_id,
                answer("folders-1"),
                None,
            )
            .await
            .unwrap());
        assert_eq!(
            configs.read().unwrap()["t"].folder_grants,
            vec![live.clone()]
        );

        // Direct legacy append_folder_grant also preserves the volume-bound grant.
        assert!(writer
            .append_folder_grant("t", &digest, &legacy, owner)
            .await
            .unwrap());
        assert_eq!(configs.read().unwrap()["t"].folder_grants, vec![live]);

        pool.close().await;
        teardown_test_db(&db).await;
    }

    #[test]
    fn merge_folder_grants_refuses_downgrading_volume_bound_grant() {
        let grant = |folder: &str, device: u64, inode: u64, volume_id: Option<&str>| {
            let mut value = serde_json::json!({
                "folder": folder,
                "device": device,
                "inode": inode,
            });
            if let Some(id) = volume_id {
                value["volume_id"] = serde_json::Value::String(id.into());
            }
            serde_json::from_value::<TriggerFolderGrant>(value).unwrap()
        };

        let bound_a = grant("/outside/a", 10, 100, Some("vol-a"));
        let unbound_a = grant("/outside/a", 10, 100, None);
        let bound_b = grant("/outside/b", 10, 200, Some("vol-b"));
        let mut grants = vec![bound_a.clone()];

        // Rejects an unbound live grant atomically when a volume-bound grant is held.
        assert!(!merge_folder_grants(
            &mut grants,
            vec![bound_b.clone(), unbound_a.clone()]
        ));
        assert_eq!(grants, vec![bound_a.clone()]);

        // Preserves a matching volume-bound grant even after st_dev changes across reboot.
        let rebooted_a = grant("/outside/a", 99, 100, Some("vol-a"));
        assert!(merge_folder_grants(&mut grants, vec![rebooted_a]));
        assert_eq!(grants, vec![bound_a.clone()]);

        // Replaces a volume-bound grant only when the incoming grant is also volume-bound.
        let replaced_a = grant("/outside/a", 20, 101, Some("vol-a2"));
        assert!(merge_folder_grants(&mut grants, vec![replaced_a.clone()]));
        assert_eq!(grants, vec![replaced_a]);

        // Upgrades a legacy grant to a volume-bound grant.
        let mut legacy_grants = vec![unbound_a];
        assert!(merge_folder_grants(
            &mut legacy_grants,
            vec![bound_a.clone()]
        ));
        assert_eq!(legacy_grants, vec![bound_a]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_writes_leave_the_registry_where_the_log_ends() {
        use super::super::triggers::TriggerConfig;
        use crate::test_support::{setup_test_db, teardown_test_db};
        use std::collections::HashMap;
        use std::sync::{Arc, RwLock};

        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let ws = Arc::new(tempfile::tempdir().unwrap());
        let configs: Arc<RwLock<HashMap<String, TriggerConfig>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let write_lock = Arc::new(tokio::sync::Mutex::new(()));
        let bus = Arc::new(bus);

        TriggerRegistryWriter {
            event_bus: &bus,
            trigger_configs: &configs,
            workspace_path: ws.path(),
            write_lock: &write_lock,
        }
        .write(
            TriggerWrite::Created,
            "t-1",
            serde_json::json!({
                "trigger_id": "t-1",
                "name": "Start",
                "slug": "racy",
                "schedule": ["0 0 2 * * *"],
                "timezone": "UTC",
                "run": { "type": "intent", "intent": "x" },
            }),
            None,
        )
        .await
        .expect("create");

        let mut handles = Vec::new();
        for writer_id in 0..2 {
            let (bus, configs, ws, write_lock) =
                (bus.clone(), configs.clone(), ws.clone(), write_lock.clone());
            handles.push(tokio::spawn(async move {
                for round in 0..8 {
                    TriggerRegistryWriter {
                        event_bus: &bus,
                        trigger_configs: &configs,
                        workspace_path: ws.path(),
                        write_lock: &write_lock,
                    }
                    .write(
                        TriggerWrite::Updated,
                        "t-1",
                        serde_json::json!({
                            "trigger_id": "t-1",
                            "name": format!("w{writer_id}-r{round}"),
                        }),
                        None,
                    )
                    .await
                    .expect("update");
                }
            }));
        }
        for h in handles {
            h.await.expect("writer task panicked");
        }

        let last_logged: String = sqlx::query_scalar(
            "SELECT payload->>'name' FROM events \
             WHERE event_type = 'TriggerUpdated' AND aggregate_id = $1 \
             ORDER BY sequence DESC LIMIT 1",
        )
        .bind("t-1")
        .fetch_one(&pool)
        .await
        .expect("last logged name");

        assert_eq!(
            configs.read().unwrap()["t-1"].name,
            last_logged,
            "the registry must agree with the newest event in the log, not with \
             whichever writer applied last"
        );
        teardown_test_db(&db).await;
    }

    mod guard_tests {
        use super::*;

        #[test]
        fn only_the_chokepoint_constructs_a_trigger_lifecycle_event() {
            use crate::test_support::source_scan::production_sources;

            const ALLOWED: [&str; 2] = [
                "ports/scheduler/trigger_writes.rs",
                "scheduler/bus_subscriber.rs",
            ];

            let mut offenders: Vec<String> = Vec::new();
            for (rel, text) in production_sources() {
                if ALLOWED.contains(&rel.as_str()) {
                    continue;
                }
                for event in TRIGGER_LIFECYCLE_EVENTS {
                    let ctor = format!("SystemEvent::{} {{", event);
                    if text.contains(&ctor) && !text.contains(&format!("{} .. }}", ctor)) {
                        offenders.push(format!("{rel}: {event}"));
                    }
                }
            }
            offenders.sort();
            assert!(
                offenders.is_empty(),
                "a trigger lifecycle event must be written through \
             LucidosEngine::emit_trigger_write (or the free emit_trigger_write), \
             so the registry is consistent before the caller's next read. \
             Constructed outside the chokepoint in:\n  {}",
                offenders.join("\n  ")
            );
        }
    }
}
