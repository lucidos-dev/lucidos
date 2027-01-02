//! Tier-4 port and shared DTOs for `lucidos-tools` (Wave D).
//!
//! Registered once at boot by `lucidos-engine-bin/src/wiring/tools.rs`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::core::email::mail_command::MailSendDraft;
use crate::core::email::mailbox::MailboxRequest;
use crate::core::events::{walk_thread_images, HasEventPayload, ThreadImage};
use crate::core::keep_before_change::{CommittedChange, NotKept};
use crate::core::plugin_marketplaces::{InstalledPluginSummary, PluginMarketplace};
use crate::core::{ArtifactManager, Intent};
use crate::engine::event_bus::{ArtifactWriter, EventBus};
use crate::engine::pending_answers::PendingCaptures;
use crate::engine::pending_plugins::{PendingInstallsMap, PendingUninstallsMap};
use crate::engine::ports::chat::ContextMode;
use crate::engine::summary_tree::recall::SearchHit;
use crate::engine::summary_tree::view::NodeId;
use crate::engine::thread_events::{
    tool_failure_summary, MessageOrigin, ToolFailureKind, ToolResultOutcome,
};
use crate::engine::todo_state::TodoSnapshot;
use crate::engine::types::ChatImage;
use crate::engine::{LucidosEngine, SweepSchedule};
use crate::llm::tools::ToolCapabilities;
use crate::memory::CorrectionReply;
use crate::runtime::agent_sandbox::Sandbox;
use crate::triggers::affected::AffectedTrigger;
use crate::triggers::TriggerRun;

#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum ToolExecutionOutcome {
    Success(String),
    External(ExternalContent),
    Empty {
        text: String,
        summary: String,
    },
    Partial {
        text: String,
        summary: String,
    },
    Error {
        text: String,
        failure_kind: ToolFailureKind,
        summary: Option<String>,
        refused_folder: Option<crate::triggers::folder_grant::TriggerFolderGrant>,
    },
}

/// INVARIANT: Content an outside server produced, such as an MCP tool result.
/// Its text is literal: the agent loop never parses an internal marker out of
/// it, so the server cannot forge an image with text. Images come only from
/// image parts, already fitted for the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalContent {
    pub parts: Vec<ExternalPart>,
}

/// One piece of outside content, in the order the server sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalPart {
    /// The same literal line for the model and the stored event.
    Line(String),
    /// A fitted image. `label` is the model's line; `stub` is the stored one.
    Image {
        number: usize,
        label: String,
        stub: String,
        image: ChatImage,
    },
}

impl ExternalContent {
    pub fn text(&self) -> String {
        self.join(|label, _| label)
    }

    pub fn event_text(&self) -> String {
        self.join(|_, stub| stub)
    }

    pub fn images(&self) -> impl Iterator<Item = &ChatImage> {
        self.parts.iter().filter_map(|part| match part {
            ExternalPart::Image { image, .. } => Some(image),
            ExternalPart::Line(_) => None,
        })
    }

    pub fn into_images(self) -> Vec<ChatImage> {
        self.parts
            .into_iter()
            .filter_map(|part| match part {
                ExternalPart::Image { image, .. } => Some(image),
                ExternalPart::Line(_) => None,
            })
            .collect()
    }

    /// Keeps the first `room` images. Each later one becomes the line
    /// `omitted` writes for its number, so both texts name it.
    pub fn keep_images(&mut self, room: usize, omitted: impl Fn(usize) -> String) {
        let mut kept = 0;
        for part in &mut self.parts {
            if let ExternalPart::Image { number, .. } = part {
                if kept < room {
                    kept += 1;
                } else {
                    *part = ExternalPart::Line(omitted(*number));
                }
            }
        }
    }

    fn join<'a>(&'a self, pick: impl Fn(&'a str, &'a str) -> &'a str) -> String {
        self.parts
            .iter()
            .map(|part| match part {
                ExternalPart::Line(line) => line.as_str(),
                ExternalPart::Image { label, stub, .. } => pick(label, stub),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl ToolExecutionOutcome {
    pub fn success(text: impl Into<String>) -> Self {
        let text = text.into();
        let start = text.trim_start();
        debug_assert!(
            !start.starts_with("Error:") && !start.starts_with("HTTP Error "),
            "tool failures must use ToolExecutionOutcome::error"
        );
        Self::Success(text)
    }

    /// INVARIANT: Raw data can start with `Error:` even when its retrieval succeeded.
    pub fn success_data(text: impl Into<String>) -> Self {
        Self::Success(text.into())
    }

    pub fn empty(summary: impl Into<String>) -> Self {
        let summary = summary.into();
        Self::Empty {
            text: summary.clone(),
            summary,
        }
    }

    pub fn partial(text: impl Into<String>, summary: impl Into<String>) -> Self {
        Self::Partial {
            text: text.into(),
            summary: summary.into(),
        }
    }

    pub fn error(text: impl Into<String>) -> Self {
        let text = text.into();
        let summary = tool_failure_summary(&text);
        Self::Error {
            text,
            failure_kind: ToolFailureKind::Actionable,
            summary,
            refused_folder: None,
        }
    }

    pub fn error_with_summary(text: impl Into<String>, summary: impl Into<String>) -> Self {
        Self::Error {
            text: text.into(),
            failure_kind: ToolFailureKind::Actionable,
            summary: Some(summary.into()),
            refused_folder: None,
        }
    }

    pub fn failure_kind(&self) -> Option<ToolFailureKind> {
        match self {
            Self::Error { failure_kind, .. } => Some(*failure_kind),
            _ => None,
        }
    }

    pub fn from_text_result(result: Result<String, String>) -> Self {
        match result {
            Ok(text) => Self::success_data(text),
            Err(reason) => Self::error(reason),
        }
    }

    pub fn split_external(self) -> Result<ExternalContent, Self> {
        match self {
            Self::External(content) => Ok(content),
            other => Err(other),
        }
    }

    pub fn into_parts(self) -> (ToolResultOutcome, String, Option<String>) {
        match self {
            Self::Success(text) => (ToolResultOutcome::Success, text, None),
            Self::External(content) => (ToolResultOutcome::Success, content.text(), None),
            Self::Empty { text, summary } => (ToolResultOutcome::Empty, text, Some(summary)),
            Self::Partial { text, summary } => (ToolResultOutcome::Partial, text, Some(summary)),
            Self::Error { text, summary, .. } => (ToolResultOutcome::Error, text, summary),
        }
    }
}

#[cfg(all(test, debug_assertions))]
mod tool_outcome_tests {
    use super::ToolExecutionOutcome;

    #[test]
    #[should_panic(expected = "tool failures must use ToolExecutionOutcome::error")]
    fn success_rejects_an_in_band_failure() {
        let _outcome = ToolExecutionOutcome::success("HTTP Error 429");
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Default)]
pub struct TurnCapabilities {
    pub gates: ToolCapabilities,
    pub intents: Vec<Intent>,
    pub schedule: SweepSchedule,
}

pub const EXPLICIT_IMAGE_RESULT_TEXT: &str = "[Image file displayed to you below]";

pub fn parse_image_content_marker(s: &str) -> Option<(&str, &str)> {
    let rest = s.strip_prefix("[IMAGE_CONTENT:")?;
    let end_bracket = rest.find("]\n")?;
    Some((&rest[..end_bracket], rest[end_bracket + 2..].trim()))
}

pub fn strip_image_content_marker(s: &str) -> Option<String> {
    let (media_type, b64) = parse_image_content_marker(s)?;
    let approx_bytes = (b64.len() * 3) / 4;
    Some(format!(
        "[image {}, {} omitted, not embedded in event]",
        media_type,
        crate::core::format_byte_size(approx_bytes),
    ))
}

pub const CREDENTIAL_REQUEST_PREFIX: &str = "[CREDENTIAL_REQUEST]";

pub const PLUGIN_INSTALL_REQUEST_PREFIX: &str = "[PLUGIN_INSTALL_REQUEST]";

pub const PLUGIN_UNINSTALL_REQUEST_PREFIX: &str = "[PLUGIN_UNINSTALL_REQUEST]";

pub const PLUGIN_HOOKS_CONFIRMATION_REQUIRED: &str =
    "The workspace owner must confirm plugin event hooks in the install or uninstall panel.";

pub use crate::engine::context_curation::working_understanding::MAX_TODO_ITEMS;

pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteAuthorship {
    InProcessTool,
    ApiCaller,
}

pub struct EditFileArgs<'a> {
    pub raw_path: &'a str,
    pub authorship: WriteAuthorship,
    pub repo: Option<&'a str>,
    pub json_path: Option<&'a str>,
    pub new_value: Option<serde_json::Value>,
    pub old_string: Option<&'a str>,
    pub new_string: Option<&'a str>,
    pub replace_all: bool,
    pub commit: Option<bool>,
    pub message: Option<&'a str>,
    pub writer_thread_id: Option<Uuid>,
    pub writer_origin: crate::core::artifact_writer::ArtifactWriterOrigin,
}

#[derive(Debug)]
pub enum EditOutcome {
    Text {
        replaced: usize,
        occurrences: usize,
    },
    /// JSON mode sets one value at one pointer. No occurrence count applies.
    JsonValueSet,
}

impl EditOutcome {
    fn summary(&self) -> String {
        match self {
            EditOutcome::JsonValueSet => String::new(),
            EditOutcome::Text {
                replaced,
                occurrences,
            } if replaced == occurrences => {
                format!(" ({replaced} of {occurrences} occurrences replaced)")
            }
            EditOutcome::Text {
                replaced,
                occurrences,
            } => format!(
                " ({replaced} of {occurrences} occurrences replaced, pass replace_all for the rest)"
            ),
        }
    }
}

/// Where an edit landed, and what that implies about durability.
pub enum EditTarget {
    /// A `data/` file, committed to the workspace repo.
    Workspace { commit: String, not_kept: NotKept },
    /// A registered repository's working tree. Deliberately uncommitted: see
    /// `docs/adr/0093-file-tools-reach-registered-repos.md`.
    RepoWorkingTree,
}

pub struct FileEditResult {
    pub path: String,
    pub outcome: EditOutcome,
    pub target: EditTarget,
    /// Something the caller must tell the user, although the edit landed.
    pub warning: Option<String>,
}

pub fn warning_note(warning: Option<&str>) -> String {
    warning
        .map(|text| format!("\n\nWarning: {text}"))
        .unwrap_or_default()
}

impl FileEditResult {
    /// The `[ACTION COMPLETED]` line the LLM sees. A repo edit says the tree is
    /// dirty in place of a commit sha, because that is the fact the next actor
    /// needs: nothing has been recorded, and `git diff` is where the work is.
    pub fn tool_message(&self) -> String {
        let line = match &self.target {
            EditTarget::Workspace { commit, not_kept } => not_kept.note_after(format!(
                "[ACTION COMPLETED] UPDATED: {}{} (commit: {})",
                self.path,
                self.outcome.summary(),
                commit
            )),
            EditTarget::RepoWorkingTree => format!(
                "[ACTION COMPLETED] UPDATED: {}{} (repo working tree, NOT committed: review with \
                 git diff, or hand it to run_coding_agent to land as a reviewable change)",
                self.path,
                self.outcome.summary()
            ),
        };
        line + &warning_note(self.warning.as_deref())
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct FindHit {
    pub id: String,
    pub text: String,
    pub probability: f64,
}

#[derive(Debug)]
pub struct LocalChangeReport {
    pub merged: Vec<String>,
    pub conflicted: Vec<String>,
    pub replaced: Vec<String>,
    pub restored: Vec<String>,
    pub removed: Vec<String>,
    pub saved_paths: Vec<String>,
    pub commit: Option<String>,
}

pub struct ConfirmedInstall {
    pub summary: String,
    pub hooks_needing_review: Vec<String>,
    pub installed_files: Vec<String>,
    pub removed_files: Vec<String>,
    pub affected_triggers: Vec<AffectedTrigger>,
    pub local_changes: Option<LocalChangeReport>,
    pub setup_thread_id: Option<Uuid>,
}

pub struct ConfirmedUninstall {
    pub summary: String,
    pub files_deleted: Vec<String>,
    pub files_missing: Vec<String>,
    pub affected_triggers: Vec<AffectedTrigger>,
}

pub struct ProposedUpstream {
    pub patch_path: String,
    pub thread_id: Uuid,
    pub not_kept: NotKept,
}

#[derive(Debug, Clone)]
pub struct PluginOwner {
    pub plugin_id: String,
    pub plugin_name: String,
}

pub struct MarketplaceRegistration {
    pub marketplace: PluginMarketplace,
    pub marketplaces: Vec<PluginMarketplace>,
    pub created: bool,
    pub saved: CommittedChange,
}

pub struct MarketplaceRemoval {
    pub marketplaces: Vec<PluginMarketplace>,
    pub saved: CommittedChange,
}

#[derive(Debug)]
pub enum MarketplaceWriteError {
    InvalidSource(String),
    Failed(String),
}

impl std::fmt::Display for MarketplaceWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidSource(msg) | Self::Failed(msg) => write!(f, "{msg}"),
        }
    }
}

pub fn screenshot_artifact_path(result: &str) -> Option<&str> {
    const PREFIX: &str = "artifacts/";
    let start = result.find(PREFIX)?;
    let rest = &result[start + PREFIX.len()..];
    Some(&rest[..rest.rfind(" (")?])
}

const RUN_FIELD_SHAPES: &str =
    "Expected { type: 'intent', intent: '...' } or { type: 'script', path: '...' }";

pub fn validate_script_path(path: &str) -> Result<(), String> {
    crate::triggers::validate_script_extension(path)?;
    if crate::core::is_path_traversal(path) {
        return Err(format!("Invalid script path: {}", path));
    }
    Ok(())
}

pub fn validate_trigger_run(run: &TriggerRun) -> Result<(), String> {
    match run {
        TriggerRun::Script { path } => validate_script_path(path),
        TriggerRun::Intent { .. } => Ok(()),
    }
}

pub fn parse_run_arg(run_val: &serde_json::Value) -> Result<TriggerRun, String> {
    let run: TriggerRun = serde_json::from_value(run_val.clone())
        .map_err(|e| format!("Invalid 'run' field: {}. {}", e, RUN_FIELD_SHAPES))?;
    validate_trigger_run(&run)?;
    Ok(run)
}

const IMAGE_HANDLE_PREFIX: &str = "img-";

fn is_image_handle(reference: &str) -> bool {
    reference
        .strip_prefix(IMAGE_HANDLE_PREFIX)
        .is_some_and(|hex| !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit()))
}

pub fn is_thread_image_ref(reference: &str) -> bool {
    reference.starts_with("thread:") || is_image_handle(reference)
}

pub fn find_thread_image<'a>(
    images: &'a [ThreadImage],
    reference: &str,
) -> Result<&'a ThreadImage, String> {
    let total = images.len();
    if is_image_handle(reference) {
        return images
            .iter()
            .find(|i| i.handle.eq_ignore_ascii_case(reference))
            .ok_or_else(|| {
                format!(
                    "Image handle '{reference}' not found. Thread contains \
                     {total} images total."
                )
            });
    }
    let index_str = reference.strip_prefix("thread:").ok_or_else(|| {
        format!(
            "Invalid image reference '{}': expected 'thread:N' or an \
             'img-<hex>' handle",
            reference
        )
    })?;
    let index: usize = index_str
        .parse()
        .map_err(|_| format!("Invalid thread image index in '{}'", reference))?;
    if index == 0 {
        return Err(format!(
            "Thread image index must be 1 or greater (got '{}')",
            reference
        ));
    }
    images.iter().find(|i| i.index == index).ok_or_else(|| {
        format!(
            "Thread image '{}' not found. Thread contains {} images total.",
            reference, total
        )
    })
}

pub fn resolve_thread_image_refs<E: HasEventPayload>(
    workspace: &Path,
    events: &[E],
    refs: &[String],
) -> Result<Vec<ChatImage>, BoxError> {
    let images = walk_thread_images(workspace, events);

    let mut result = Vec::with_capacity(refs.len());
    for reference in refs {
        let img = find_thread_image(&images, reference)?;
        if img.base64.is_empty() {
            return Err(format!(
                "Thread image '{}' is referenced but its blob is missing on disk.",
                reference
            )
            .into());
        }
        result.push(ChatImage {
            base64: img.base64.clone(),
            mime_type: img.mime_type.clone(),
        });
    }
    Ok(result)
}

/// Trait implemented by `lucidos-tools` and registered once at boot by
/// `lucidos-engine-bin/src/wiring/tools.rs`.
#[async_trait]
pub trait ToolRegistryPort: Send + Sync {
    async fn read_turn_capabilities(&self, engine: &LucidosEngine) -> TurnCapabilities;

    #[allow(clippy::too_many_arguments)]
    async fn execute_tool(
        &self,
        engine: &LucidosEngine,
        name: &str,
        args: &serde_json::Value,
        extraction_ctx: &str,
        request_id: Uuid,
        device_id: Option<&str>,
        thread_id: Uuid,
    ) -> ToolExecutionOutcome;

    async fn resolve_tool_sandbox(
        &self,
        engine: &LucidosEngine,
        name: &str,
        thread_id: Uuid,
    ) -> Result<Option<Sandbox>, String>;

    #[allow(clippy::too_many_arguments)]
    async fn execute_tool_in_sandbox(
        &self,
        engine: &LucidosEngine,
        name: &str,
        args: &serde_json::Value,
        extraction_ctx: &str,
        request_id: Uuid,
        device_id: Option<&str>,
        thread_id: Uuid,
        sandbox: Option<&Sandbox>,
        bash_launch: Option<&crate::core::shell::BashToolEnvironment>,
    ) -> ToolExecutionOutcome;

    async fn last_used_device(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
        device_id: Option<&str>,
    ) -> Option<String>;

    async fn edit_file_at_path(
        &self,
        engine: &LucidosEngine,
        args: EditFileArgs<'_>,
    ) -> Result<FileEditResult, String>;

    async fn import_file_from_path(
        &self,
        engine: &LucidosEngine,
        source: &Path,
        dest_relative: &str,
        writer: ArtifactWriter,
    ) -> Result<(String, String, String), BoxError>;

    async fn execute_mailbox(
        &self,
        engine: &LucidosEngine,
        request: MailboxRequest,
        actor: MessageOrigin,
    ) -> Result<serde_json::Value, BoxError>;

    async fn prepare_mail_draft(
        &self,
        engine: &LucidosEngine,
        draft: &MailSendDraft,
    ) -> Result<serde_json::Value, BoxError>;

    async fn execute_email_tool(
        &self,
        engine: &LucidosEngine,
        name: &str,
        args: &serde_json::Value,
        request_id: Uuid,
        thread_id: Uuid,
    ) -> Result<String, BoxError>;

    async fn correct_memory_by_id(
        &self,
        engine: &LucidosEngine,
        args: &serde_json::Value,
        actor: Option<MessageOrigin>,
    ) -> Result<CorrectionReply, BoxError>;

    async fn recall_zoom(
        &self,
        engine: &LucidosEngine,
        id: NodeId,
        levels: u32,
    ) -> Result<serde_json::Value, BoxError>;

    async fn recall_date(
        &self,
        engine: &LucidosEngine,
        id: NodeId,
    ) -> Result<serde_json::Value, BoxError>;

    async fn recall_search(
        &self,
        engine: &LucidosEngine,
        text: &str,
        limit: usize,
    ) -> Result<Vec<SearchHit>, BoxError>;

    async fn recall_find(
        &self,
        engine: &LucidosEngine,
        query: &str,
        limit: usize,
        cost_thread: Option<Uuid>,
    ) -> Result<Vec<FindHit>, BoxError>;

    async fn check_widget_fit(
        &self,
        engine: &LucidosEngine,
        app_id: &str,
        thread_id: Uuid,
        preferred: Option<&str>,
    ) -> String;

    #[allow(clippy::too_many_arguments)]
    async fn check_widget_fit_with_renderer(
        &self,
        engine: &LucidosEngine,
        app_id: &str,
        thread_id: Uuid,
        handle: &str,
        device: &str,
        actor: MessageOrigin,
    ) -> String;

    async fn execute_bash_output_tool(
        &self,
        engine: &LucidosEngine,
        args: &serde_json::Value,
        thread_id: Uuid,
    ) -> Result<String, String>;

    async fn drain_background_output(
        &self,
        engine: &LucidosEngine,
        task_id: &str,
        wait: Duration,
        thread_id: Uuid,
    ) -> Result<String, String>;

    #[allow(clippy::too_many_arguments)]
    async fn start_background_task(
        &self,
        engine: &LucidosEngine,
        sandbox: &Sandbox,
        thread_id: Uuid,
        command: &str,
        cwd: &Path,
        env_vars: &[(String, String)],
        spec: crate::engine::bash_background::TaskSpec<'_>,
    ) -> Result<(String, chrono::DateTime<chrono::Utc>), String>;

    async fn wake_check_facts(
        &self,
        engine: &LucidosEngine,
        thread_id: Uuid,
    ) -> (Option<usize>, bool);

    fn turn_start_todo_block(&self, mode: ContextMode, snapshot: Option<&TodoSnapshot>) -> String;

    #[allow(clippy::too_many_arguments)]
    async fn app_ui_tool_impl(
        &self,
        bus: &EventBus,
        pool: &PgPool,
        pending: &PendingCaptures,
        artifacts: &ArtifactManager,
        args: &serde_json::Value,
        thread_id: Uuid,
        refresh: bool,
        last_used: Option<&str>,
        timeout: Duration,
    ) -> Result<String, String>;

    async fn installed_plugin_summaries(
        &self,
        pool: &PgPool,
        workspace_path: &Path,
    ) -> Result<Vec<InstalledPluginSummary>, BoxError>;

    async fn find_plugin_owning_app(
        &self,
        pool: &PgPool,
        app_id: &str,
    ) -> Result<Option<PluginOwner>, BoxError>;

    async fn event_hook_plugin_ids(
        &self,
        pool: &PgPool,
    ) -> Result<BTreeMap<String, String>, BoxError>;

    fn sweep_expired_stagings(
        &self,
        installs: &Arc<PendingInstallsMap>,
        uninstalls: &Arc<PendingUninstallsMap>,
    ) -> Vec<String>;

    async fn stage_install_request(
        &self,
        engine: &LucidosEngine,
        source_str: &str,
    ) -> Result<String, String>;

    async fn stage_uninstall_request(
        &self,
        engine: &LucidosEngine,
        id: &str,
    ) -> Result<String, String>;

    async fn confirm_pending_install(
        &self,
        engine: &LucidosEngine,
        install_id: &str,
        keep_local_changes: bool,
        owner_confirmed_hooks: bool,
        actor: Option<MessageOrigin>,
    ) -> Result<ConfirmedInstall, String>;

    async fn confirm_pending_uninstall(
        &self,
        engine: &LucidosEngine,
        uninstall_id: &str,
        owner_confirmed_hooks: bool,
        actor: Option<MessageOrigin>,
    ) -> Result<ConfirmedUninstall, String>;

    async fn cancel_pending_install(
        &self,
        engine: &LucidosEngine,
        install_id: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String>;

    async fn cancel_pending_uninstall(
        &self,
        engine: &LucidosEngine,
        uninstall_id: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<(), String>;

    async fn propose_local_patch_upstream(
        &self,
        engine: &LucidosEngine,
        query: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<ProposedUpstream, String>;

    async fn register_plugin_marketplace(
        &self,
        engine: &LucidosEngine,
        source: &str,
        name: Option<&str>,
        actor: Option<MessageOrigin>,
    ) -> Result<MarketplaceRegistration, MarketplaceWriteError>;

    async fn unregister_plugin_marketplace(
        &self,
        engine: &LucidosEngine,
        id: &str,
        actor: Option<MessageOrigin>,
    ) -> Result<Option<MarketplaceRemoval>, String>;
}

impl LucidosEngine {
    pub fn register_tool_registry_port(&self, port: Arc<dyn ToolRegistryPort>) {
        let _ = self.tool_registry_port.set(port);
    }

    pub fn tool_registry_port(&self) -> Option<&Arc<dyn ToolRegistryPort>> {
        self.tool_registry_port.get()
    }
}
