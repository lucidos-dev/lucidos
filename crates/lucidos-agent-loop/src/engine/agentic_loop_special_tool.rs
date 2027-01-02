use super::helpers::HelpersExt;
use crate::api_shared::workspace_operations::{
    send_outbound_operation, ACK_REMOTE_START, REMOTE_START_STARTED,
};
use crate::engine::port_adapters::LoopPortExt;
use crate::engine::ports::tools::{ExternalPart, ToolExecutionOutcome};
use uuid::Uuid;

use crate::engine::http::workspace_client::{
    self, cross_workspace_http_client, CrossWorkspaceSpawn, WorkspaceCallCtx,
};
use crate::engine::thread_events::{
    ActorMode, AnswerKind, EventChannel, EventMeta, SpawnVerdict, WakeMode,
};
use crate::engine::LucidosEngine;
use crate::llm::tool_names as tn;
use crate::triggers::{normalize_route_setting, validate_trigger_reasoning_effort};
use lucidos_gateway_stamp::workspace_operation::{RoutingRequest, WorkspaceOperation};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Relation {
    Child(WakeMode),
    Top,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct SpawnSource {
    thread_id: Uuid,
    tool_called_event_id: Option<Uuid>,
}

pub(crate) fn parse_relation(
    args: &serde_json::Value,
    parent_is_home: bool,
) -> Result<Relation, String> {
    let declared = WakeMode::from_arg(optional_string_arg(args, "wake_mode")?)?;
    let child = || Relation::Child(WakeMode::for_spawn(declared, parent_is_home));
    match args.get("relation") {
        None | Some(serde_json::Value::Null) => Ok(child()),
        Some(serde_json::Value::String(s)) => match s.as_str() {
            "child" | "sub" => Ok(child()),
            "top" if declared.is_some() => Err(
                "wake_mode applies to relation \"child\" only: a top thread never reports back"
                    .to_string(),
            ),
            "top" => Ok(Relation::Top),
            other => Err(format!(
                "relation must be \"child\" or \"top\", got {:?}",
                other
            )),
        },
        Some(other) => Err(format!(
            "relation must be \"child\" or \"top\", got {}",
            other
        )),
    }
}

fn parse_hook_args(args: &serde_json::Value) -> Result<crate::core::event_hooks::HookArgs, String> {
    match args.get("hook_args") {
        Some(value) if !value.is_null() => serde_json::from_value(value.clone()).map_err(|_| {
            "hook_args must be an object mapping argument names to string values.".into()
        }),
        _ => Ok(Default::default()),
    }
}

fn valid_coding_agent_ids(registry: &crate::runtime::AgentRegistry) -> String {
    registry
        .registered_id_strs()
        .into_iter()
        .map(|id| format!("{id:?}"))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn parse_coding_agent(
    registry: &crate::runtime::AgentRegistry,
    args: &serde_json::Value,
) -> Result<Option<crate::runtime::CodingAgent>, String> {
    match args.get("coding_agent") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => {
            let normalized = s.replace('_', "-");
            registry.parse_agent(&normalized).map(Some).ok_or_else(|| {
                format!(
                    "coding_agent must be one of {}, got {:?}",
                    valid_coding_agent_ids(registry),
                    s
                )
            })
        }
        Some(other) => Err(format!(
            "coding_agent must be one of {}, got {}",
            valid_coding_agent_ids(registry),
            other
        )),
    }
}

pub(crate) fn pick_installed_coding_agent(
    requested: Option<crate::runtime::CodingAgent>,
    registered: &[crate::runtime::CodingAgent],
    is_installed: impl Fn(crate::runtime::CodingAgent) -> bool,
) -> Result<crate::runtime::CodingAgent, String> {
    if let Some(agent) = requested.filter(|a| is_installed(*a)) {
        return Ok(agent);
    }
    let installed: Vec<crate::runtime::CodingAgent> = registered
        .iter()
        .copied()
        .filter(|a| is_installed(*a))
        .collect();
    match (requested, installed.first()) {
        (None, Some(first)) => Ok(*first),
        (Some(asked), Some(alt)) => Err(format!(
            "{} is not installed on this machine. {} is installed: retry with \
             coding_agent \"{}\", or omit coding_agent.",
            asked.display_name(),
            alt.display_name(),
            alt.as_str()
        )),
        (_, None) => Err(
            "No coding agent is installed on this machine, so no session can start. \
             Tell the user to install a coding agent or set a binary path in \
             Settings → Coding Agents."
                .to_string(),
        ),
    }
}

pub fn sub_thread_route_overrides(
    args: &serde_json::Value,
    caller: &crate::core::ResolvedModelSelection,
) -> Result<crate::core::ResolvedModelSelection, String> {
    let pinned_model = normalize_route_setting(optional_string_arg(args, "model")?);
    let pinned_effort =
        validate_trigger_reasoning_effort(optional_string_arg(args, "reasoning_effort")?)?;
    let inherited = match pinned_model {
        Some(model) if caller.model.as_ref() != Some(&model) => {
            crate::core::ResolvedModelSelection {
                model: Some(model),
                ..Default::default()
            }
        }
        _ => caller.clone(),
    };
    Ok(crate::core::ResolvedModelSelection {
        reasoning_effort: pinned_effort.or(inherited.reasoning_effort),
        ..inherited
    })
}

fn optional_string_arg<'a>(
    args: &'a serde_json::Value,
    key: &str,
) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => Ok(Some(s.as_str())),
        Some(other) => Err(format!("{} must be a string, got {}", key, other)),
    }
}

pub(crate) fn spawn_origin(
    spawning_thread_id: Uuid,
    tool_called_event_id: Option<Uuid>,
) -> Option<crate::engine::thread_events::MessageOrigin> {
    Some(crate::engine::thread_events::MessageOrigin::ThreadLink {
        thread_id: spawning_thread_id,
        title: None,
        spawning_event_id: tool_called_event_id,
        mode: ActorMode::Agent,
        direction: crate::engine::thread_events::ThreadDirection::Parent,
    })
}

/// The most characters of an MCP call's arguments its permission card shows.
const MCP_CARD_ARGUMENT_CHARS: usize = 20_000;

/// The arguments an MCP card shows, with `secrets` masked as on the call's step.
fn mcp_arguments_summary(tool_args: &serde_json::Value, secrets: &[String]) -> String {
    let mut redacted = tool_args.clone();
    crate::core::redact_subprocess_output_in_json(&mut redacted, secrets);
    let text = serde_json::to_string_pretty(&redacted).unwrap_or_else(|_| redacted.to_string());
    let Some((end, _)) = text.char_indices().nth(MCP_CARD_ARGUMENT_CHARS) else {
        return text;
    };
    format!(
        "Showing the first {MCP_CARD_ARGUMENT_CHARS} of {} characters. Tap the step to see the \
         rest.\n{}",
        text.chars().count(),
        &text[..end]
    )
}

fn child_report_contract(mode: WakeMode) -> &'static str {
    match mode {
        WakeMode::Wake => {
            "Its wake_mode is \"wake\": when it finishes, this conversation \
             automatically resumes with its results, so you don't need to check on it."
        }
        WakeMode::WakeWhenAllDone => {
            "Its wake_mode is \"wake-when-all-done\": its clean report is filed while \
             another child you spawned that way is still working, and the last one to \
             finish resumes this conversation. A failure resumes it at once."
        }
        WakeMode::NoWake => {
            "Its wake_mode is \"no-wake\": no finish resumes this conversation, not even \
             a failure. Its report is filed for your next turn. Its prompt decides who \
             reads the result. If the user waits for this answer and the prompt says to \
             report to you, tell it with follow_up_child_thread that the user reads \
             that thread."
        }
    }
}

#[easy_ext::ext(AgenticLoopSpecialToolExt)]
pub(crate) impl LucidosEngine {
    async fn pick_installed_coding_agent(
        &self,
        requested: Option<crate::runtime::CodingAgent>,
    ) -> Result<crate::runtime::CodingAgent, String> {
        let registered = self.agent_registry().registered_coding_agents();
        let installed = self
            .agent_registry()
            .installed_coding_agents(self.pool(), &self.model_routes())
            .await;
        pick_installed_coding_agent(requested, &registered, |agent| installed.contains(&agent))
    }
}

fn coding_agent_label(agent: crate::runtime::CodingAgent) -> &'static str {
    agent.display_name()
}

impl Relation {
    pub(crate) fn spawn_linkage(
        self,
        spawning_thread_id: Uuid,
        tool_called_event_id: Option<Uuid>,
    ) -> (Option<Uuid>, Option<Uuid>) {
        match self {
            Self::Child(_) => (Some(spawning_thread_id), tool_called_event_id),
            Self::Top => (None, None),
        }
    }

    pub(crate) fn wake_mode(self) -> Option<WakeMode> {
        match self {
            Self::Child(mode) => Some(mode),
            Self::Top => None,
        }
    }

    pub(crate) fn run_thread_success_text(self, thread_id: Uuid, workspace: &str) -> String {
        let link = crate::core::store::thread_link(workspace, thread_id);
        match self {
            Self::Child(mode) => format!(
                "Thread started (thread_id: {thread_id}). {contract} \
                 Continue with other work or tell the user you've delegated this \
                 subtask: [Open thread]({link})",
                contract = child_report_contract(mode),
            ),
            Self::Top => format!(
                "Top-level thread started (thread_id: {thread_id}). It \
                 runs independently and will NOT report back to this conversation. Tell \
                 the user you've started a separate thread for \
                 them to follow: [Open thread]({link})",
            ),
        }
    }

    pub(crate) fn queued_spawn_text(self, label: &str, thread_id: Uuid, position: usize) -> String {
        let base = format!(
            "{label} queued at position {position} in the Thread Queue — Lucidos is at \
             background capacity. It starts automatically when a slot frees; its \
             thread_id will be {thread_id}."
        );
        match self {
            Self::Child(mode) => format!("{base} {}", child_report_contract(mode)),
            Self::Top => format!(
                "{base} It runs independently and will NOT report back to this \
                 conversation."
            ),
        }
    }

    pub(crate) fn run_coding_agent_success_text(
        self,
        thread_id: Uuid,
        workspace: &str,
        coding_agent: crate::runtime::CodingAgent,
        cross_workspace: bool,
    ) -> String {
        let label = coding_agent_label(coding_agent);
        let link = crate::core::store::thread_link(workspace, thread_id);
        let location = if cross_workspace {
            format!(" in workspace '{workspace}'")
        } else {
            String::new()
        };
        match self {
            Self::Child(mode) => {
                let reply_location = if cross_workspace {
                    format!(" in the {workspace} workspace")
                } else {
                    String::new()
                };
                format!(
                    "{label} session started{location} (thread_id: {thread_id}). \
                     {contract} Tell the user you've started a new {label} thread{reply_location} \
                     and include this link: [Open thread]({link})",
                    contract = child_report_contract(mode),
                )
            }
            Self::Top => format!(
                "Top-level {label} session started{location} (thread_id: {thread_id}). It runs \
                 independently and will NOT report back to this conversation. Include the link \
                 in your reply so the user can follow it: [Open thread]({link})",
            ),
        }
    }
}

fn remote_coding_agent_request(
    target: &str,
    thread_id: Uuid,
    spawn: CrossWorkspaceSpawn<'_>,
    ctx: &WorkspaceCallCtx,
) -> RoutingRequest {
    // Only the destination knows which picker rows are offered there.
    let spawn = CrossWorkspaceSpawn {
        model: spawn.model.map(str::trim),
        reasoning_effort: spawn.reasoning_effort.map(str::trim),
        ..spawn
    };
    let body = workspace_client::merge_caller_fields(
        workspace_client::build_cross_workspace_coding_agent_body(thread_id, &spawn),
        ctx,
    );
    RoutingRequest {
        via: None,
        to: Some(target.to_string()),
        operation: WorkspaceOperation::Spawn {
            body: body.as_object().expect("spawn body is an object").clone(),
        },
    }
}

fn unverified_remote_spawn(reason: &str, target: &str, thread_id: Uuid) -> ToolExecutionOutcome {
    let link = crate::core::store::thread_link(target, thread_id);
    ToolExecutionOutcome::error_with_summary(
        format!("Error: {reason} Inspect [the requested thread]({link}) before retrying."),
        "Remote thread start could not be verified",
    )
}

fn remote_coding_agent_reply(
    status: axum::http::StatusCode,
    reply: &serde_json::Value,
    target: &str,
    thread_id: Uuid,
    coding_agent: crate::runtime::CodingAgent,
) -> ToolExecutionOutcome {
    if !status.is_success() {
        let reason = format!("Routed spawn in {target} returned HTTP {status}");
        return if status.is_server_error() {
            unverified_remote_spawn(&reason, target, thread_id)
        } else {
            ToolExecutionOutcome::error_with_summary(
                format!("Error: {reason}"),
                crate::engine::thread_events::http_tool_failure(status.as_u16()),
            )
        };
    }
    if reply["thread_id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        != Some(thread_id)
    {
        return unverified_remote_spawn(
            "The gateway did not acknowledge the requested thread.",
            target,
            thread_id,
        );
    }
    let link = crate::core::store::thread_link(target, thread_id);
    if let Some(start) = reply[ACK_REMOTE_START]
        .as_str()
        .filter(|start| *start != REMOTE_START_STARTED)
    {
        return ToolExecutionOutcome::success(format!(
            "Top-level {} thread created in workspace '{target}'. {start} \
             Include this link in your reply: [Open thread]({link})",
            coding_agent_label(coding_agent)
        ));
    }
    ToolExecutionOutcome::success(format!(
        "Top-level {} thread accepted in workspace '{target}'. It runs independently. \
         Include this link in your reply: [Open thread]({link})",
        coding_agent_label(coding_agent)
    ))
}

pub(super) struct ChatAskOutcome {
    pub result: ToolExecutionOutcome,
    pub quiet: bool,
    pub quiet_reply: Option<String>,
}

impl ChatAskOutcome {
    fn failed(result: impl Into<String>) -> Self {
        Self {
            result: ToolExecutionOutcome::error(result),
            quiet: false,
            quiet_reply: None,
        }
    }
}

#[easy_ext::ext(SpecialToolDispatchExt)]
pub(super) impl LucidosEngine {
    /// `None` when the stored secrets cannot be read, so nothing could mask them.
    async fn mcp_card_arguments(
        &self,
        tool_args: &serde_json::Value,
        round_masks: &[String],
    ) -> Option<String> {
        let mut secrets = self.tool_call_secret_values().await?;
        secrets.extend_from_slice(round_masks);
        Some(mcp_arguments_summary(tool_args, &secrets))
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_special_tool(
        &self,
        tool_name: &str,
        tool_args: &serde_json::Value,
        thread_id: Uuid,
        user_images: Option<&[crate::engine::types::ChatImage]>,
        device_id: Option<&str>,
        tool_called_event_id: Option<Uuid>,
        tool_use_id: &str,
        meta: &EventMeta,
        cancel_token: &crate::tokio_util::sync::CancellationToken,
        caller_route: &crate::core::ResolvedModelSelection,
        round_masks: &[String],
    ) -> Option<ToolExecutionOutcome> {
        let failure = |text: String| Some(ToolExecutionOutcome::error(text));
        if tool_name == tn::CAPTURE_APP || tool_name == tn::REFRESH_APP {
            let last_used = self.last_used_device(thread_id, device_id).await;
            Some(ToolExecutionOutcome::from_text_result(
                crate::engine::port_adapters::app_ui_tool_impl(
                    self,
                    &self.event_bus,
                    &self.pool,
                    &self.pending_captures,
                    &self.artifact_manager,
                    tool_args,
                    thread_id,
                    tool_name == tn::REFRESH_APP,
                    last_used.as_deref(),
                    crate::engine::ports::tools::CAPTURE_TIMEOUT,
                )
                .await,
            ))
        } else if tool_name == tn::RUN_CODING_AGENT || tool_name == tn::RUN_CLAUDE_LEGACY {
            let prompt = tool_args["prompt"].as_str().unwrap_or("");
            if prompt.is_empty() {
                failure("Error: prompt is required".to_string())
            } else {
                let hook_args = match parse_hook_args(tool_args) {
                    Ok(args) => args,
                    Err(e) => return failure(format!("Error: {e}")),
                };
                let parent_is_home =
                    crate::engine::home_thread::spawner_is_home(&self.pool, thread_id).await;
                let relation = match parse_relation(tool_args, parent_is_home) {
                    Ok(r) => r,
                    Err(e) => return failure(format!("Error: {e}")),
                };
                let requested_agent = match parse_coding_agent(self.agent_registry(), tool_args) {
                    Ok(agent) => agent,
                    Err(e) => return failure(format!("Error: {e}")),
                };
                for (arg, owner) in [
                    (
                        "allowed_tools",
                        "Settings → Permissions → Coding agent permissions",
                    ),
                    ("append_system_prompt", "the engine's own session prompt"),
                ] {
                    if tool_args.get(arg).is_some_and(|v| !v.is_null()) {
                        return failure(format!(
                            "Error: run_coding_agent does not take `{arg}` — it is owned by \
                             {owner} and a value here would be ignored. Remove it and re-spawn."
                        ));
                    }
                }
                let workspace_arg = tool_args
                    .get("workspace")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let current_ws = if workspace_arg.is_some() {
                    Some(self.workspace_name())
                } else {
                    None
                };
                if let Some(target_ws) = workspace_arg.filter(|w| Some(*w) != current_ws.as_deref())
                {
                    return Some(
                        self.cross_workspace_run_coding_agent(
                            prompt,
                            target_ws,
                            relation,
                            requested_agent
                                .unwrap_or_else(|| self.agent_registry().default_coding_agent()),
                            tool_args,
                            &hook_args,
                            user_images.is_some_and(|images| !images.is_empty()),
                            tool_use_id,
                            SpawnSource {
                                thread_id,
                                tool_called_event_id,
                            },
                        )
                        .await,
                    );
                }
                let coding_agent = match self.pick_installed_coding_agent(requested_agent).await {
                    Ok(agent) => agent,
                    Err(e) => return failure(format!("Error: {e}")),
                };
                let agent_id = coding_agent.agent_id();
                let spawn_model = match self
                    .agent_registry()
                    .validate_model(&agent_id, tool_args.get("model").and_then(|v| v.as_str()))
                {
                    Ok(m) => m,
                    Err(e) => return failure(format!("Error: {e}")),
                };
                let spawn_effort = match self.agent_registry().validate_effort(
                    &agent_id,
                    spawn_model.as_deref(),
                    tool_args.get("reasoning_effort").and_then(|v| v.as_str()),
                ) {
                    Ok(e) => e,
                    Err(e) => return failure(format!("Error: {e}")),
                };
                let surface = crate::runtime::intelligence_ladder::LadderSurface::from(agent_id);
                if let Err(e) = crate::runtime::intelligence_ladder::check_agent_pick_with_registry(
                    self.pool(),
                    &self.model_routes(),
                    self.agent_registry(),
                    surface,
                    spawn_model.as_deref(),
                    spawn_effort.as_deref(),
                    None,
                )
                .await
                {
                    return failure(format!("Error: {e}"));
                }
                let (parent_thread_id, spawning_event_id) =
                    relation.spawn_linkage(thread_id, tool_called_event_id);
                let origin = spawn_origin(thread_id, tool_called_event_id);

                if let Some(err) = removed_repo_alias_error(tool_args) {
                    return failure(err.to_string());
                }
                let folder_input = tool_args
                    .get("folder")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if folder_input.is_none() && !crate::paths::has_lucidos_source() {
                    return failure(format!(
                        "Error: {}",
                        crate::engine::ports::agent_session::err_no_lucidos_source()
                    ));
                }
                let mut spawn_repo_id: Option<String> = None;
                let mut spawn_app_id: Option<String> = None;
                if let Some(folder_in) = folder_input {
                    use crate::engine::ports::agent_session::{
                        classify_resolved_folder, resolve_folder_input, FolderClassification,
                    };
                    let ws_root = self.workspace_path().to_path_buf();
                    let pool = self.pool.clone();
                    let folder_in_owned = folder_in.to_string();
                    // INVARIANT: Snapshot the repo registry up front. The classifier's
                    // `external_repo_match` closure is sync; without this
                    // snapshot it would have to await, and a no-op closure
                    // would mean External never matches and every registered
                    // external repo would fall through to UnrecognisedPath.
                    let registered_repos =
                        match crate::core::repositories::RepositoryStore::list(&pool).await {
                            Ok(list) => list,
                            Err(e) => {
                                return failure(format!("Error: Failed to list repositories: {e}"));
                            }
                        };
                    use crate::core::repositories::{match_repository, RepositoryMatch};
                    let canonical = match match_repository(&registered_repos, &folder_in_owned) {
                        RepositoryMatch::One(repo) => Some(std::path::PathBuf::from(repo.path)),
                        RepositoryMatch::Several(refusal) => {
                            return failure(format!("Error: {refusal}"))
                        }
                        RepositoryMatch::None => {
                            resolve_folder_input(&folder_in_owned, &ws_root, |_| Ok(None)).ok()
                        }
                    };
                    let Some(folder_abs) = canonical else {
                        return failure(format!(
                            "Error: `folder` value '{folder_in_owned}' could not be resolved — \
                             not a registered repo and not a path on disk in this workspace."
                        ));
                    };
                    let lucidos_root =
                        crate::engine::default_repository::default_repository(&registered_repos)
                            .await
                            .map(|r| std::path::PathBuf::from(&r.path));
                    let class = classify_resolved_folder(
                        &folder_abs,
                        &ws_root,
                        lucidos_root.as_deref(),
                        |p| {
                            registered_repos
                                .iter()
                                .find(|r| std::path::Path::new(&r.path) == p)
                                .map(|r| std::path::PathBuf::from(&r.path))
                        },
                    );
                    match class {
                        Ok(FolderClassification::Lucidos { .. }) => {}
                        Ok(FolderClassification::App { app_id, .. }) => {
                            spawn_app_id = Some(app_id);
                        }
                        Ok(FolderClassification::External { repo_root }) => {
                            if let Some(repo) = registered_repos
                                .iter()
                                .find(|r| std::path::Path::new(&r.path) == repo_root)
                            {
                                spawn_repo_id = Some(repo.id.to_string());
                            } else {
                                return failure(format!(
                                    "Error: Repository at '{}' is not registered. Use manage_repositories action='add' first.",
                                    crate::core::home_path::abbreviate(repo_root.as_path())
                                ));
                            }
                        }
                        Err(e) => return failure(format!("Error: {e}")),
                    }
                }
                let repo_id = spawn_repo_id;

                let resolved_images: Option<Vec<crate::engine::types::ChatImage>> = match tool_args
                    .get("images")
                {
                    Some(serde_json::Value::Array(arr)) => {
                        let refs: Vec<String> = arr
                            .iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect();
                        if refs.len() != arr.len() {
                            return failure("Error: `images` entries must be strings".to_string());
                        }
                        let events = match self
                            .event_store
                            .get_thread_events(&thread_id.to_string())
                            .await
                        {
                            Ok(evts) => evts,
                            Err(e) => {
                                return failure(format!("Error: Failed to load thread events: {e}"))
                            }
                        };
                        match crate::engine::ports::tools::resolve_thread_image_refs(
                            &self.workspace_path,
                            &events,
                            &refs,
                        ) {
                            Ok(imgs) => Some(imgs),
                            Err(e) => return failure(format!("Error: {e}")),
                        }
                    }
                    _ => None,
                };

                let caller_title = tool_args["title"].as_str();
                let images = resolved_images.as_deref().or(user_images);
                if let Err(error) = self
                    .authorize_coding_agent_spawn(thread_id, tool_use_id)
                    .await
                {
                    return failure(error);
                }
                let cc_thread_id = uuid::Uuid::new_v4();
                let request = crate::engine::thread_queue::ThreadQueueRequest::CodingAgent {
                    hook_args,
                    depth: 0,
                    prompt: prompt.to_string(),
                    cc_thread_id,
                    image_hashes: self.queued_image_hashes(images).await,
                    device_id: device_id.map(str::to_string),
                    parent_thread_id,
                    spawning_event_id,
                    wake_mode: relation.wake_mode(),
                    repo_id,
                    title: caller_title.map(str::to_string),
                    app_id: spawn_app_id,
                    coding_agent,
                    model: spawn_model,
                    reasoning_effort: spawn_effort,
                    origin,
                };
                let outcome = self.thread_queue.submit(request, None).await;
                Some(ToolExecutionOutcome::success(if outcome.admitted {
                    let ws = current_ws.unwrap_or_else(|| self.workspace_name());
                    relation.run_coding_agent_success_text(cc_thread_id, &ws, coding_agent, false)
                } else {
                    relation.queued_spawn_text(
                        &format!("{} session", coding_agent_label(coding_agent)),
                        cc_thread_id,
                        outcome.position,
                    )
                }))
            }
        } else if tool_name == tn::RUN_THREAD {
            let prompt = tool_args["prompt"].as_str().unwrap_or("");
            if prompt.is_empty() {
                failure("Error: prompt is required".to_string())
            } else {
                let hook_args = match parse_hook_args(tool_args) {
                    Ok(args) => args,
                    Err(e) => return failure(format!("Error: {e}")),
                };
                let parent_is_home =
                    crate::engine::home_thread::spawner_is_home(&self.pool, thread_id).await;
                let relation = match parse_relation(tool_args, parent_is_home) {
                    Ok(r) => r,
                    Err(e) => return failure(format!("Error: {e}")),
                };
                let overrides = match sub_thread_route_overrides(tool_args, caller_route) {
                    Ok(overrides) => overrides,
                    Err(e) => return failure(format!("Error: {e}")),
                };
                let requested = normalize_route_setting(tool_args["model"].as_str()).is_some()
                    || normalize_route_setting(tool_args["reasoning_effort"].as_str()).is_some();
                if requested {
                    if let Err(e) =
                        crate::runtime::intelligence_ladder::check_agent_pick_with_registry(
                            self.pool(),
                            &self.model_routes(),
                            self.agent_registry(),
                            crate::runtime::intelligence_ladder::LadderSurface::Chat,
                            overrides.model.as_deref(),
                            overrides.reasoning_effort.as_deref(),
                            overrides.provider.as_deref(),
                        )
                        .await
                    {
                        return failure(format!("Error: {e}"));
                    }
                }
                let (parent_thread_id, spawning_event_id) =
                    relation.spawn_linkage(thread_id, tool_called_event_id);
                let origin = spawn_origin(thread_id, tool_called_event_id);
                let max_live_children = self
                    .thread_queue
                    .policy()
                    .await
                    .max_concurrent_children_per_thread;
                Some(
                    match LucidosEngine::check_thread_recursion_guard(
                        &self.pool,
                        thread_id,
                        max_live_children,
                    )
                    .await
                    {
                        Err(guard_err) => {
                            ToolExecutionOutcome::error(format!("Error: {guard_err}"))
                        }
                        Ok(_) => {
                            let child_thread_id = uuid::Uuid::new_v4();
                            // INVARIANT: Resolved and clamped now, so the child's eager
                            // MessageReceived stamps the route it runs on.
                            let route = crate::engine::port_adapters::chat_port(self)
                                .resolve_available_route_overrides(
                                    &self.pool,
                                    &self.model_routes(),
                                    None,
                                    None,
                                    None,
                                    overrides,
                                )
                                .await;
                            let caller_title = tool_args["title"].as_str();
                            // INVARIANT: The eager MessageReceived (a Child relation child's
                            // active_children_count must increment before the parent
                            // can complete this turn) lives in the Thread Queue
                            // executor's `prepare` hook — `submit` awaits it inline
                            // on the admitted path, preserving the ordering.
                            let request =
                                crate::engine::thread_queue::ThreadQueueRequest::SubThread {
                                    hook_args,
                                    depth: 0,
                                    prompt: prompt.to_string(),
                                    child_thread_id,
                                    parent_thread_id,
                                    spawning_event_id,
                                    wake_mode: relation.wake_mode(),
                                    title: caller_title.map(str::to_string),
                                    model: route.model,
                                    reasoning_effort: route.reasoning_effort,
                                    provider: route.provider,
                                    pre_emitted_origin: None,
                                    origin,
                                };
                            let outcome = self.thread_queue.submit(request, None).await;
                            ToolExecutionOutcome::success(if outcome.admitted {
                                relation.run_thread_success_text(
                                    child_thread_id,
                                    &self.workspace_name(),
                                )
                            } else {
                                relation.queued_spawn_text(
                                    "Thread",
                                    child_thread_id,
                                    outcome.position,
                                )
                            })
                        }
                    },
                )
            }
        } else if let Some((server_id, mcp_tool_name)) = crate::mcp::parse_mcp_tool_name(tool_name)
        {
            use crate::engine::mcp_permission::{
                mcp_gate, unlisted_trigger_refusal, McpAsk, McpGate,
            };

            let mcp = self.mcp_manager();
            let (auto_approve, server_name) = {
                let statuses = mcp.list_servers().await.unwrap_or_default();
                let server = statuses.iter().find(|s| s.id == server_id);
                (
                    server.map(|s| s.auto_approve).unwrap_or(false),
                    server
                        .map(|s| s.name.clone())
                        .unwrap_or_else(|| server_id.clone()),
                )
            };

            if let Some(refusal) = mcp
                .not_enabled_refusal(thread_id, &server_id, tool_name)
                .await
            {
                return failure(format!("Error: {refusal}"));
            }

            let firing_trigger = if meta.channel == Some(EventChannel::Trigger) {
                crate::engine::mcp_permission::trigger_of_thread(self, thread_id).await
            } else {
                None
            };
            let listed_by_trigger = firing_trigger
                .as_ref()
                .is_some_and(|t| t.mcp_servers.contains(&server_id));
            match mcp_gate(auto_approve, meta.channel, listed_by_trigger) {
                McpGate::Proceed => {}
                McpGate::Refuse => {
                    crate::engine::mcp_permission::notify_unlisted_trigger_mcp_call(
                        self,
                        thread_id,
                        firing_trigger.as_ref(),
                        &server_name,
                    )
                    .await;
                    return failure(unlisted_trigger_refusal(tool_name, &server_id));
                }
                McpGate::Ask => {
                    let Some(args_summary) = self.mcp_card_arguments(tool_args, round_masks).await
                    else {
                        return failure(format!(
                            "Error: MCP tool '{tool_name}' did not run. Lucidos could not read \
                             the stored secrets it hides on the permission card. Try again later."
                        ));
                    };
                    if let McpAsk::Refuse(refusal) = self
                        .ask_mcp_permission(
                            &server_id,
                            &server_name,
                            &mcp_tool_name,
                            tool_name,
                            tool_args,
                            &args_summary,
                            thread_id,
                            tool_use_id,
                            meta,
                            cancel_token,
                        )
                        .await
                    {
                        return failure(refusal);
                    }
                }
            }

            let earlier_edits = self
                .artifact_manager
                .keep_before_command(Some(thread_id))
                .await;
            Some(
                match mcp
                    .call_tool(thread_id, &server_id, &mcp_tool_name, tool_args.clone())
                    .await
                {
                    Ok((output, _, _)) => {
                        match tokio::task::spawn_blocking(move || {
                            super::mcp_content::render_mcp_output(output)
                        })
                        .await
                        {
                            Ok(mut content) => {
                                let note = earlier_edits.note();
                                let line = note.map(|note| ExternalPart::Line(note.to_string()));
                                content.parts.extend(line);
                                ToolExecutionOutcome::External(content)
                            }
                            Err(e) => ToolExecutionOutcome::error(earlier_edits.note_after(
                                format!("Error: MCP tool result could not be read: {e}"),
                            )),
                        }
                    }
                    Err(e) => ToolExecutionOutcome::error(
                        earlier_edits.note_after(format!("Error: MCP tool call failed: {e}")),
                    ),
                },
            )
        } else {
            None
        }
    }

    async fn authorize_coding_agent_spawn(
        &self,
        thread_id: Uuid,
        tool_use_id: &str,
    ) -> Result<(), String> {
        use crate::engine::agent_question::QuestionAsker;
        use crate::engine::ports::agent_session::{
            describe_spawn_refusal, spawn_provenance, trigger_start_card, SpawnRefusal,
        };
        use crate::engine::thread_events::permission::PermissionChoice;
        let mut asked = std::collections::HashSet::new();
        loop {
            let (refusal, card) = {
                let _guard = self.trigger_write_lock().lock().await;
                let provenance = spawn_provenance(self.pool(), thread_id).await;
                let Some(refusal) =
                    describe_spawn_refusal(self.pool(), provenance, &self.trigger_configs).await
                else {
                    return Ok(());
                };
                let card = match &refusal {
                    SpawnRefusal::UngrantedTrigger { trigger_id, .. }
                        if asked.insert(trigger_id.clone()) =>
                    {
                        trigger_start_card(&self.trigger_configs, thread_id, trigger_id, false)
                    }
                    _ => None,
                };
                (refusal, card)
            };
            let Some(card) = card else {
                return Err(format!("Error: {refusal}"));
            };
            let question_id = format!(
                "{tool_use_id}:trigger-start:{}",
                card.breadth
                    .as_deref()
                    .expect("trigger start card has a trigger")
            );
            let (words, mut request) = card.into_parts();
            request.prepared = Some(question_id.clone());
            let outcome = self
                .walk_question_batch(
                    thread_id,
                    &question_id,
                    &words.questions(),
                    None,
                    QuestionAsker {
                        cc_session_id: String::new(),
                        channel: EventChannel::Chat,
                        permission_request: Some(request.clone()),
                        prepared_card: None,
                    },
                )
                .await
                .map_err(|error| {
                    format!("Error: Could not ask for coding agent permission: {error}")
                })?;
            let answer = outcome
                .answer_kinds
                .into_iter()
                .next()
                .and_then(|kind| serde_json::from_value::<AnswerKind>(kind).ok());
            let allowed = match answer {
                Some(AnswerKind::Selected { option_id }) => matches!(
                    request.choices.get(&option_id),
                    Some(
                        PermissionChoice::Grant { .. }
                            | PermissionChoice::GrantTriggerCodingAgent { .. }
                    )
                ),
                _ => false,
            };
            if !allowed {
                return Err("Error: The coding agent start was declined.".into());
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn cross_workspace_run_coding_agent(
        &self,
        prompt: &str,
        target_ws: &str,
        relation: Relation,
        coding_agent: crate::runtime::CodingAgent,
        tool_args: &serde_json::Value,
        hook_args: &crate::core::event_hooks::HookArgs,
        has_current_images: bool,
        tool_use_id: &str,
        source: SpawnSource,
    ) -> ToolExecutionOutcome {
        if matches!(relation, Relation::Child(_)) {
            return ToolExecutionOutcome::error(format!(
                "Error: cross-workspace run_coding_agent (workspace=\"{}\") requires \
                 relation=\"top\" — child-thread auto-resume callbacks across \
                 workspaces are unsupported. Set relation=\"top\" if the spawn \
                 should run independently in {0}, or omit the workspace \
                 parameter for a same-workspace child thread.",
                target_ws
            ));
        }
        let remote = target_ws
            .split_once('@')
            .filter(|_| !target_ws.contains(['/', '\\']));
        let target = if let Some((workspace, pairing)) = remote {
            use lucidos_gateway_constants::is_valid_workspace_id;
            if !is_valid_workspace_id(workspace) || !is_valid_workspace_id(pairing) {
                return ToolExecutionOutcome::error(format!(
                    "Error: invalid routed workspace '{target_ws}'. Use the workspace slug and pairing name as <workspace>@<pairing>."
                ));
            }
            if tool_args["images"]
                .as_array()
                .map_or(has_current_images, |images| !images.is_empty())
            {
                return ToolExecutionOutcome::error("Error: the paired-workspace tool cannot forward images. Use `lucidos spawn-thread --image <path>` with the same destination and model picks, or pass `images: []` to send text only.");
            }
            None
        } else {
            match crate::engine::http::workspace_resolver::resolve_workspace(target_ws, None) {
                Ok(t) => Some(t),
                Err(e) => {
                    return ToolExecutionOutcome::error(format!(
                        "Error: cannot resolve workspace '{target_ws}': {e}"
                    ))
                }
            }
        };
        let title = tool_args
            .get("title")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        if let Some(err) = removed_repo_alias_error(tool_args) {
            return ToolExecutionOutcome::error(err);
        }
        let folder = tool_args
            .get("folder")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let ctx = WorkspaceCallCtx {
            self_workspace: self.workspace_name(),
            source_thread_id: Some(source.thread_id),
            source_event_id: source.tool_called_event_id,
            mode: ActorMode::Agent,
        };
        let spawn = CrossWorkspaceSpawn {
            hook_args,
            prompt,
            title,
            folder,
            coding_agent: Some(coding_agent),
            model: tool_args.get("model").and_then(|v| v.as_str()),
            reasoning_effort: tool_args.get("reasoning_effort").and_then(|v| v.as_str()),
        };
        let Some(target) = target else {
            if let Err(error) = self
                .authorize_coding_agent_spawn(source.thread_id, tool_use_id)
                .await
            {
                return ToolExecutionOutcome::error(error);
            }
            let thread_id = Uuid::new_v4();
            let request = remote_coding_agent_request(target_ws, thread_id, spawn, &ctx);
            return match send_outbound_operation(
                request,
                source.thread_id,
                SpawnVerdict::Allowed.to_header(),
            )
            .await
            {
                Ok(reply) => remote_coding_agent_reply(
                    reply.status,
                    &reply.json,
                    target_ws,
                    thread_id,
                    coding_agent,
                ),
                Err(error) if error.status.is_server_error() => unverified_remote_spawn(
                    "The gateway could not verify that the thread started.",
                    target_ws,
                    thread_id,
                ),
                Err(error) => ToolExecutionOutcome::error(format!("Error: {}", error.message)),
            };
        };
        let agent_id = coding_agent.agent_id();
        let discovers_models = self
            .agent_registry()
            .capabilities(&agent_id)
            .is_some_and(|caps| caps.supports_model_discovery);
        let model = if discovers_models {
            spawn
                .model
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_string)
        } else {
            match self.agent_registry().validate_model(&agent_id, spawn.model) {
                Ok(m) => m,
                Err(e) => return ToolExecutionOutcome::error(format!("Error: {e}")),
            }
        };
        let effort_model = if discovers_models {
            None
        } else {
            model.as_deref()
        };
        let reasoning_effort = match self.agent_registry().validate_effort(
            &agent_id,
            effort_model,
            spawn.reasoning_effort,
        ) {
            Ok(e) => e,
            Err(e) => return ToolExecutionOutcome::error(format!("Error: {e}")),
        };
        let spawn = CrossWorkspaceSpawn {
            model: model.as_deref(),
            reasoning_effort: reasoning_effort.as_deref(),
            ..spawn
        };
        if let Err(error) = self
            .authorize_coding_agent_spawn(source.thread_id, tool_use_id)
            .await
        {
            return ToolExecutionOutcome::error(error);
        }
        match crate::engine::http::workspace_client::spawn_coding_agent_in_workspace(
            cross_workspace_http_client(),
            &target,
            &spawn,
            &ctx,
            &target.proto,
            crate::core::base_path::gateway_port().as_deref(),
            &SpawnVerdict::Allowed,
        )
        .await
        {
            Ok(cc_thread_id) => ToolExecutionOutcome::success(
                relation.run_coding_agent_success_text(cc_thread_id, target_ws, coding_agent, true),
            ),
            Err(e) => ToolExecutionOutcome::error(format!("Error: {e}")),
        }
    }

    /// INVARIANT: Chat-side `ask_user_question`: walks the question batch via
    /// `walk_question_batch(channel=Chat)` and returns the joined
    /// `{question_text: answer_label}` map as a JSON string. The `Chat`
    /// channel is what makes `answer_pending_question` skip the CC-only
    /// resume side-effects (no `CodingAgentPromptSent`, no `ContinuationRequested`).
    /// The card's `message` renders in the turn `meta` belongs to.
    async fn handle_chat_ask_user_question(
        &self,
        thread_id: Uuid,
        tool_use_id: &str,
        tool_args: &serde_json::Value,
        meta: &EventMeta,
        prepared: crate::engine::permission::prepare::PreparedAsk,
    ) -> ChatAskOutcome {
        let original = tool_args
            .get("questions")
            .unwrap_or(&serde_json::Value::Null);
        let questions = prepared.questions(original).clone();
        if !questions.is_array() {
            return ChatAskOutcome::failed(
                "Error: `questions` must be an array of question objects",
            );
        }

        let (permission_request, prepared_card) = prepared.into_binding();

        use crate::engine::agent_question::{card_message, CardMessage};
        let message = card_message(tool_args).map(|text| CardMessage { text, meta });
        let outcome = self
            .walk_question_batch(
                thread_id,
                tool_use_id,
                &questions,
                message,
                crate::engine::agent_question::QuestionAsker {
                    cc_session_id: String::new(),
                    channel: EventChannel::Chat,
                    permission_request,
                    prepared_card,
                },
            )
            .await;
        let outcome = match outcome {
            Ok(o) => o,
            Err(e) => {
                crate::log_legacy!(
                    "[AskUserQuestion] chat walk failed for {thread_id}/{tool_use_id}: {e}"
                );
                return ChatAskOutcome::failed(format!("Error: ask_user_question failed: {e}"));
            }
        };

        if outcome.answer_kinds.is_empty() {
            return ChatAskOutcome::failed(
                "Error: `questions` array was empty — pass at least one question",
            );
        }

        use crate::engine::agent_question::{build_hook_answers, with_answer_images, AnswerImages};
        let answers = build_hook_answers(
            &outcome.answer_kinds,
            &questions,
            AnswerImages::AttachedBlocks,
        );
        let result = serde_json::to_string(&answers).unwrap_or_else(|_| answers.to_string());
        ChatAskOutcome {
            result: ToolExecutionOutcome::success_data(with_answer_images(
                result,
                &outcome.answer_kinds,
            )),
            quiet: outcome.quiet,
            quiet_reply: outcome.quiet_reply,
        }
    }
}

fn removed_repo_alias_error(tool_args: &serde_json::Value) -> Option<&'static str> {
    tool_args
        .get("repo")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|_| "Error: `repo` was renamed to `folder`. Pass `folder` instead.")
}

#[cfg(test)]
#[path = "agentic_loop_special_tool_tests.rs"]
mod tests;
