use super::super::LucidosEngine;
use crate::engine::event_bus::SystemEvent;
use crate::engine::trigger_writes::{
    trigger_grant_answer_notice, RequestedTriggerGrants, TriggerWrite,
};
use crate::llm::tool_names as tn;
use crate::scheduler::cron_rules::cron_tz_or_utc;
use crate::scheduler::cron_rules::{parse_cron_arg, ValidatedCron};
use crate::triggers::{
    normalize_mcp_servers, normalize_route_setting, resolve_trigger_provider_update,
    validate_trigger_provider, validate_trigger_reasoning_effort, ActorField, ContinueKeySpec,
    EventSubscription, TriggerRun, ACTOR_FIELD_KEY,
};

const TRIGGER_SURFACE: crate::core::event_subscription::SubscriptionSurface =
    crate::core::event_subscription::SubscriptionSurface::Trigger;

pub(crate) fn check_scheduling_tool_in_trigger(
    tool_name: &str,
    target_trigger_id: Option<&str>,
    active_trigger_id: Option<&str>,
    active_trigger_name: Option<&str>,
) -> Option<String> {
    let active_id = active_trigger_id?;

    match tool_name {
        tn::CREATE_TRIGGER
        | tn::UPDATE_TRIGGER
        | tn::DELETE_TRIGGER
        | tn::PAUSE_TRIGGER
        | tn::RESUME_TRIGGER => {}
        _ => return None,
    }

    let display_name = active_trigger_name.unwrap_or("(unknown)");
    let preamble = format!(
        "Error: Scheduling tools are disabled during scheduled trigger fires. \
         You are currently executing trigger '{}' (id: {}). \
         Execute the trigger's steps directly instead.",
        display_name, active_id
    );

    match tool_name {
        tn::CREATE_TRIGGER | tn::UPDATE_TRIGGER => Some(format!(
            "{} If you need to stop this trigger from re-firing, call delete_trigger or pause_trigger on id={}.",
            preamble, active_id
        )),
        tn::DELETE_TRIGGER | tn::PAUSE_TRIGGER | tn::RESUME_TRIGGER => match target_trigger_id {
            Some(t) if t == active_id => None,
            _ => Some(format!(
                "{} Only {} on id={} (this trigger itself) is permitted from inside a fire.",
                preamble, tool_name, active_id
            )),
        },
        _ => None,
    }
}

#[derive(Debug, PartialEq)]
struct RoutePinUpdate {
    model: Option<Option<String>>,
    reasoning_effort: Option<Option<String>>,
    provider: Option<Option<String>>,
}

fn route_pin_update(
    registry: &crate::llm::ModelRegistry,
    existing: &crate::triggers::TriggerConfig,
    args: &serde_json::Value,
) -> Result<RoutePinUpdate, String> {
    let model = args
        .get("model")
        .map(|v| normalize_route_setting(v.as_str()));
    let reasoning_effort = args
        .get("reasoning_effort")
        .map(|v| validate_trigger_reasoning_effort(v.as_str()))
        .transpose()?;
    let provider = resolve_trigger_provider_update(
        registry,
        existing,
        model.as_ref().map(Option::as_deref),
        args.get("provider").map(|v| v.as_str()),
    )?;
    Ok(RoutePinUpdate {
        model,
        reasoning_effort,
        provider,
    })
}

fn trigger_grant_status(asked: bool, wakes_thread: bool) -> String {
    if asked {
        format!("\n\n{}", trigger_grant_answer_notice(wakes_thread))
    } else {
        String::new()
    }
}

fn required_id(args: &serde_json::Value, key: &str) -> Result<String, String> {
    args[key]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("{key} is required"))
}

#[easy_ext::ext(SchedulerExt)]
pub(crate) impl LucidosEngine {
    fn registered_trigger(
        &self,
        trigger_id: &str,
    ) -> Result<crate::triggers::TriggerConfig, String> {
        self.trigger_configs
            .read()
            .unwrap()
            .get(trigger_id)
            .cloned()
            .ok_or_else(|| format!("No trigger found with ID {trigger_id}"))
    }

    async fn execute_scheduler_tool(
        &self,
        name: &str,
        args: &serde_json::Value,
        thread_id: uuid::Uuid,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let actor = Some(super::agent_tool_actor(thread_id));
        let active_id = crate::scheduler::user_tasks::current_trigger_id();
        let active_name = active_id.as_deref().and_then(|id| {
            self.trigger_configs
                .read()
                .unwrap()
                .get(id)
                .map(|c| c.name.clone())
        });
        let target_id = args.get("trigger_id").and_then(|v| v.as_str());
        if let Some(err) = check_scheduling_tool_in_trigger(
            name,
            target_id,
            active_id.as_deref(),
            active_name.as_deref(),
        ) {
            return Err(err.into());
        }

        match name {
            "create_trigger" => {
                let name = args["name"].as_str().unwrap_or("");
                let subscriptions = parse_on_arg(args.get("on"))?;
                let event_warnings = crate::core::event_subscription::check_subscriptions(
                    &self.pool,
                    &subscriptions,
                    TRIGGER_SURFACE,
                )
                .await?;

                let tz_val = self.user_timezone.read().await.clone();
                if tz_val.is_empty() {
                    return Err("User timezone is not set. Call set_preference(key=\"timezone\", value=\"…\") before creating triggers.".into());
                }
                let tz = cron_tz_or_utc(&tz_val, "create_trigger");

                let cron = if args.get("cron").is_some() && !args["cron"].is_null() {
                    parse_cron_arg(&args["cron"], tz)?
                } else {
                    ValidatedCron::default()
                };
                let cron_expressions = &cron.expressions;

                if name.is_empty() {
                    return Err("name is required".into());
                }
                if cron_expressions.is_empty() && subscriptions.is_empty() {
                    return Err(
                        "At least one of 'cron' or 'on' (event subscriptions) is required".into(),
                    );
                }

                let run: TriggerRun = match args.get("run") {
                    Some(run_val) if !run_val.is_null() => parse_run_arg(run_val)?,
                    _ => {
                        let prompt_text = args
                            .get("prompt_text")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if prompt_text.is_empty() {
                            return Err("'run' is required. Use { type: 'intent', intent: '...' } or { type: 'script', path: '...' }".into());
                        }
                        TriggerRun::Intent {
                            intent: prompt_text.to_string(),
                        }
                    }
                };

                let trigger_id_str = uuid::Uuid::new_v4().to_string();
                let cron_display = cron_expressions.join(", ");
                let mut event_payload = serde_json::json!({
                    "trigger_id": trigger_id_str,
                    "name": name,
                    "schedule": cron_expressions,
                    "timezone": tz_val,
                    "run": serde_json::to_value(&run).unwrap(),
                });
                if !subscriptions.is_empty() {
                    event_payload["on"] = serde_json::to_value(&subscriptions)
                        .expect("EventSubscription serialization is infallible");
                }
                if let Some(aid) = args
                    .get("app_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    event_payload["app_id"] = serde_json::json!(aid);
                }
                if args
                    .get("go_to_review")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                {
                    event_payload["go_to_review"] = serde_json::json!(true);
                }
                if let Some(gid) = args
                    .get("group_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let known = self.trigger_groups.read().unwrap().contains_key(gid);
                    if !known {
                        return Err(format!("Unknown group_id '{gid}'. Use list_trigger_groups to find an existing id or create_trigger_group first.").into());
                    }
                    event_payload["group_id"] = serde_json::json!(gid);
                }
                if let Some(model) =
                    normalize_route_setting(args.get("model").and_then(|v| v.as_str()))
                {
                    event_payload["model"] = serde_json::json!(model);
                }
                if let Some(effort) =
                    validate_trigger_reasoning_effort(args["reasoning_effort"].as_str())?
                {
                    event_payload["reasoning_effort"] = serde_json::json!(effort);
                }
                if let Some(provider) = validate_trigger_provider(
                    &self.model_registry,
                    args["model"].as_str(),
                    args["provider"].as_str(),
                )? {
                    event_payload["provider"] = serde_json::json!(provider);
                }
                let continue_key = ContinueKeySpec::parse(args.get("continue_key"))?;
                ContinueKeySpec::check_run(continue_key.as_ref(), &run)?;
                crate::runtime::intelligence_ladder::check_trigger_agent_pick(
                    &self.pool,
                    &self.model_routes(),
                    event_payload["model"].as_str(),
                    event_payload["reasoning_effort"].as_str(),
                    event_payload["provider"].as_str(),
                    continue_key.is_some(),
                )
                .await?;
                let mcp_servers = mcp_servers_arg(args.get("mcp_servers"))?.unwrap_or_default();
                if !mcp_servers.is_empty() {
                    event_payload["mcp_servers"] = serde_json::json!(mcp_servers);
                }
                if let Some(spec) = continue_key {
                    event_payload["continue_key"] = serde_json::json!(spec);
                }
                let actor_field = ActorField::parse(args.get("actor"))?;
                ActorField::check_run(actor_field.as_ref(), &run)?;
                if let Some(field) = actor_field {
                    event_payload[ACTOR_FIELD_KEY] = serde_json::json!(field);
                }

                let requested: RequestedTriggerGrants = serde_json::from_value(args.clone())?;
                let wakes_thread = requested.wake_on_grant_answer;
                let asked = self
                    .trigger_registry_writer()
                    .write_with_requested_grants(
                        TriggerWrite::Created,
                        &trigger_id_str,
                        event_payload,
                        actor,
                        requested,
                        Some(thread_id),
                        self.permission_bridge(),
                    )
                    .await?;
                let grant_status = trigger_grant_status(asked, wakes_thread);

                let trigger_desc = trigger_description(&cron_display, &subscriptions);
                let run_desc = match &run {
                    TriggerRun::Intent { intent } => {
                        let end = intent.floor_char_boundary(50);
                        format!("intent '{}'", &intent[..end])
                    }
                    TriggerRun::Script { path } => format!("script '{}'", path),
                };

                Ok(format!(
                    "[ACTION COMPLETED] Created trigger '{}' (ID: {}) running {} with {} in timezone {}.{}{}{grant_status}",
                    name, trigger_id_str, run_desc, trigger_desc, tz_val, cron.advice_suffix(),
                    warning_suffix(&event_warnings)
                ))
            }
            "list_triggers" => {
                let configs: Vec<crate::triggers::TriggerConfig> = {
                    let configs = self.trigger_configs.read().unwrap();
                    configs.values().cloned().collect()
                };

                if configs.is_empty() {
                    Ok("No triggers found.".to_string())
                } else {
                    let mut result = format!("Found {} trigger(s):\n\n", configs.len());
                    for config in &configs {
                        let status = if config.paused { "paused" } else { "active" };
                        let last_run = config
                            .last_run
                            .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
                            .unwrap_or_else(|| "never".to_string());
                        let run_info = match &config.run {
                            TriggerRun::Intent { intent } => {
                                let end = intent.floor_char_boundary(60);
                                format!("intent: {}", &intent[..end])
                            }
                            TriggerRun::Script { path } => format!("script: {}", path),
                        };
                        let trigger_type = config.trigger_type_label();
                        let schedule_display = if !config.schedule.is_empty() {
                            format!(
                                "  Schedule: {} ({})\n",
                                config.schedule.join(", "),
                                config.timezone
                            )
                        } else {
                            String::new()
                        };
                        let event_display = if config.on.is_empty() {
                            String::new()
                        } else {
                            let rendered = config
                                .on
                                .iter()
                                .map(|sub| match &sub.condition {
                                    Some(c) => format!("{} when {}", sub.event_type, c),
                                    None => sub.event_type.clone(),
                                })
                                .collect::<Vec<_>>()
                                .join(", ");
                            format!("  Event: on {}\n", rendered)
                        };
                        let mcp_display = if config.mcp_servers.is_empty() {
                            String::new()
                        } else {
                            format!("  MCP servers: {}\n", config.mcp_servers.join(", "))
                        };
                        let key_display = config
                            .continue_key
                            .as_ref()
                            .map(|spec| format!("  Continue key: {}\n", serde_json::json!(spec)))
                            .unwrap_or_default();
                        let actor_display = config
                            .actor
                            .as_ref()
                            .map(|field| format!("  Actor: {}\n", field.0))
                            .unwrap_or_default();
                        let coding_agents = if config.coding_agent_grant {
                            "allowed"
                        } else {
                            "not allowed (only the owner can grant)"
                        };
                        result.push_str(&format!(
                            "- **{}** (ID: {}) [{}]\n{}{}{}{}{}  Status: {}\n  Coding agents: {}\n  Last run: {}\n  Run: {}\n\n",
                            config.name, config.id, trigger_type, schedule_display, event_display, mcp_display, key_display, actor_display, status, coding_agents, last_run, run_info
                        ));
                    }
                    Ok(result)
                }
            }
            "update_trigger" => {
                let trigger_id = required_id(args, "trigger_id")?;
                let existing = self.registered_trigger(&trigger_id)?;

                let new_name = args.get("name").and_then(|v| v.as_str());
                let new_run: Option<TriggerRun> = match args.get("run").filter(|v| !v.is_null()) {
                    Some(v) => Some(parse_run_arg(v)?),
                    None => None,
                };
                let new_on = on_update_arg(args)?;
                let event_warnings = crate::core::event_subscription::check_subscriptions(
                    &self.pool,
                    new_on.as_deref().unwrap_or_default(),
                    TRIGGER_SURFACE,
                )
                .await?;
                let new_cron = cron_update_arg(args, &existing.timezone)?;
                let new_paused: Option<bool> = args.get("paused").and_then(|v| v.as_bool());
                let new_app_id: Option<Option<String>> = clearable_text_arg(args, "app_id");
                let new_go_to_review: Option<bool> =
                    args.get("go_to_review").and_then(|v| v.as_bool());
                let new_group_id: Option<Option<String>> = clearable_text_arg(args, "group_id");
                if let Some(Some(ref gid)) = new_group_id {
                    let known = self.trigger_groups.read().unwrap().contains_key(gid);
                    if !known {
                        return Err(format!("Unknown group_id '{gid}'. Use list_trigger_groups to find an existing id or create_trigger_group first.").into());
                    }
                }
                let RoutePinUpdate {
                    model: new_model,
                    reasoning_effort: new_reasoning_effort,
                    provider: new_provider,
                } = route_pin_update(&self.model_registry, &existing, args)?;

                let new_mcp_servers = mcp_servers_arg(args.get("mcp_servers"))?;
                let new_continue_key = continue_key_update_arg(args)?;
                let new_actor = args
                    .get("actor")
                    .map(|raw| ActorField::parse(Some(raw)))
                    .transpose()?;
                let requested: RequestedTriggerGrants = serde_json::from_value(args.clone())?;

                if new_name.is_none()
                    && new_run.is_none()
                    && new_cron.is_none()
                    && new_on.is_none()
                    && new_paused.is_none()
                    && new_app_id.is_none()
                    && new_go_to_review.is_none()
                    && new_group_id.is_none()
                    && new_model.is_none()
                    && new_reasoning_effort.is_none()
                    && new_provider.is_none()
                    && new_mcp_servers.is_none()
                    && new_continue_key.is_none()
                    && new_actor.is_none()
                    && requested.is_empty()
                {
                    return Err("At least one field besides trigger_id must be provided".into());
                }

                let mut update_payload = serde_json::json!({
                    "trigger_id": trigger_id,
                });
                let mut updated_fields = Vec::new();

                if let Some(n) = new_name {
                    update_payload["name"] = serde_json::json!(n);
                    updated_fields.push("name");
                }
                if let Some(crons) = &new_cron {
                    update_payload["schedule"] = serde_json::json!(crons.expressions);
                    updated_fields.push("schedule");
                }
                if let Some(ref run) = new_run {
                    update_payload["run"] = serde_json::to_value(run).unwrap();
                    updated_fields.push("run");
                }
                if let Some(ref subs) = new_on {
                    update_payload["on"] = serde_json::to_value(subs)
                        .expect("EventSubscription serialization is infallible");
                    updated_fields.push("on");
                }
                if let Some(paused) = new_paused {
                    update_payload["paused"] = serde_json::json!(paused);
                    updated_fields.push("paused");
                }
                if let Some(ref aid) = new_app_id {
                    update_payload["app_id"] = serde_json::json!(aid);
                    updated_fields.push("app_id");
                }
                if let Some(v) = new_go_to_review {
                    update_payload["go_to_review"] = serde_json::json!(v);
                    updated_fields.push("go_to_review");
                }
                if let Some(ref gid) = new_group_id {
                    update_payload["group_id"] = serde_json::json!(gid);
                    updated_fields.push("group_id");
                }
                if let Some(ref model) = new_model {
                    update_payload["model"] = serde_json::json!(model);
                    updated_fields.push("model");
                }
                if let Some(ref effort) = new_reasoning_effort {
                    update_payload["reasoning_effort"] = serde_json::json!(effort);
                    updated_fields.push("reasoning_effort");
                }
                if let Some(ref provider) = new_provider {
                    update_payload["provider"] = serde_json::json!(provider);
                    updated_fields.push("provider");
                }
                if let Some(ref ids) = new_mcp_servers {
                    update_payload["mcp_servers"] = serde_json::json!(ids);
                    updated_fields.push("mcp_servers");
                }
                if let Some(ref spec) = new_continue_key {
                    update_payload["continue_key"] = serde_json::json!(spec);
                    updated_fields.push("continue_key");
                }
                if let Some(ref field) = new_actor {
                    update_payload[ACTOR_FIELD_KEY] = serde_json::json!(field);
                    updated_fields.push("actor");
                }

                let updated_schedule = new_cron
                    .as_ref()
                    .map(|c| &c.expressions)
                    .unwrap_or(&existing.schedule);
                let updated_on = new_on.as_ref().unwrap_or(&existing.on);
                if updated_schedule.is_empty() && updated_on.is_empty() {
                    return Err(
                        "Trigger must have at least one cron schedule or event subscription".into(),
                    );
                }
                let mut next = existing.clone();
                next.apply_update(&update_payload);
                if crate::runtime::intelligence_ladder::trigger_update_needs_ladder_check(
                    &update_payload,
                    next.continue_key.is_some(),
                ) {
                    crate::runtime::intelligence_ladder::check_trigger_agent_pick(
                        &self.pool,
                        &self.model_routes(),
                        next.model.as_deref(),
                        next.reasoning_effort.as_deref(),
                        next.provider.as_deref(),
                        next.continue_key.is_some(),
                    )
                    .await?;
                }
                ContinueKeySpec::check_run(next.continue_key.as_ref(), &next.run)?;
                ActorField::check_run(next.actor.as_ref(), &next.run)?;
                let grant_notice = existing.unowned_edit_clears_grants(&next).then(|| {
                    crate::triggers::TriggerConfig::clear_grants_in(&mut update_payload);
                    format!("\n\n{}", existing.grants_cleared_notice())
                });

                let names_grants = !requested.is_empty();
                let wakes_thread = requested.wake_on_grant_answer;
                let asked = self
                    .trigger_registry_writer()
                    .write_with_requested_grants(
                        TriggerWrite::Updated,
                        &trigger_id,
                        update_payload,
                        actor,
                        requested,
                        Some(thread_id),
                        self.permission_bridge(),
                    )
                    .await?;
                let grant_status = if names_grants && !asked {
                    "\n\nThe trigger already has the requested grants.".to_string()
                } else {
                    trigger_grant_status(asked, wakes_thread)
                };
                if let (Some(_), Some(engine)) = (&grant_notice, self.try_clone_arc()) {
                    crate::scheduler::user_tasks::notify_trigger_grants_cleared(&engine, &existing)
                        .await;
                }

                let display_name = new_name.unwrap_or(&existing.name);
                let display_schedule = new_cron
                    .as_ref()
                    .map(|c| c.expressions.join(", "))
                    .unwrap_or_else(|| existing.schedule.join(", "));
                let advice = new_cron
                    .as_ref()
                    .map(|c| c.advice_suffix())
                    .unwrap_or_default();

                let outcome = if updated_fields.is_empty() {
                    format!("No setting changed on trigger '{display_name}' (ID: {trigger_id}).")
                } else {
                    format!(
                        "Updated trigger '{display_name}' (ID: {trigger_id}). Changed: {}.",
                        updated_fields.join(", ")
                    )
                };

                Ok(format!(
                    "[ACTION COMPLETED] {outcome} Schedule: {} ({}){}{}{grant_status}{}",
                    display_schedule,
                    existing.timezone,
                    advice,
                    warning_suffix(&event_warnings),
                    grant_notice.unwrap_or_default()
                ))
            }
            "delete_trigger" => {
                let trigger_id = required_id(args, "trigger_id")?;
                let existing = self.registered_trigger(&trigger_id)?;

                let self_deleting =
                    crate::scheduler::user_tasks::is_self_deleting_trigger(&trigger_id);

                self.emit_trigger_write(
                    TriggerWrite::Deleted,
                    &trigger_id,
                    serde_json::json!({
                        "trigger_id": trigger_id,
                        "name": existing.name,
                        "self_deleting": self_deleting,
                    }),
                    actor,
                )
                .await?;

                Ok(format!(
                    "[ACTION COMPLETED] Deleted trigger '{}' (ID: {}).",
                    existing.name, trigger_id
                ))
            }
            "pause_trigger" | "resume_trigger" => {
                let paused = name == "pause_trigger";
                let trigger_id = required_id(args, "trigger_id")?;
                let existing = self.registered_trigger(&trigger_id)?;
                if existing.paused == paused {
                    let state = if paused {
                        "already paused"
                    } else {
                        "already active"
                    };
                    return Ok(format!("Trigger '{}' is {}.", existing.name, state));
                }
                let payload = serde_json::json!({ "trigger_id": &trigger_id, "paused": paused });
                // INVARIANT: Through the chokepoint so the registry is already paused when
                // the next tool call in this same turn reads it. `pause_trigger`
                // followed by `run_trigger` is the agent-side twin of the HTTP
                // race, and it would otherwise fire the trigger it just paused.
                self.emit_trigger_write(TriggerWrite::Updated, &trigger_id, payload, actor)
                    .await?;
                let action = if paused { "Paused" } else { "Resumed" };
                Ok(format!(
                    "[ACTION COMPLETED] {} trigger '{}' (ID: {}).",
                    action, existing.name, trigger_id
                ))
            }
            tn::RUN_TRIGGER => {
                let trigger_id = required_id(args, "trigger_id")?;
                match self.run_trigger_off_schedule(&trigger_id).await {
                    Ok(outcome) => Ok(format!("[ACTION COMPLETED] {}", outcome.message())),
                    Err(refusal) => Err(refusal.message().into()),
                }
            }
            "list_trigger_groups" => {
                let mut groups: Vec<crate::triggers::TriggerGroup> = {
                    let g = self.trigger_groups.read().unwrap();
                    g.values().cloned().collect()
                };
                groups.sort_by(|a, b| a.order.cmp(&b.order).then(a.created.cmp(&b.created)));

                if groups.is_empty() {
                    return Ok("No trigger groups found.".to_string());
                }

                let mut counts: std::collections::HashMap<String, usize> =
                    std::collections::HashMap::new();
                {
                    let configs = self.trigger_configs.read().unwrap();
                    for c in configs.values() {
                        if let Some(ref gid) = c.group_id {
                            *counts.entry(gid.clone()).or_insert(0) += 1;
                        }
                    }
                }
                let mut result = format!("Found {} trigger group(s):\n\n", groups.len());
                for g in &groups {
                    let n = counts.get(&g.id).copied().unwrap_or(0);
                    result.push_str(&format!(
                        "- **{}** (ID: {}) order={} members={}\n",
                        g.name, g.id, g.order, n
                    ));
                }
                Ok(result)
            }
            "create_trigger_group" => {
                use crate::engine::trigger_group_writes::CreateTriggerGroupError;
                let raw_name = args["name"].as_str().unwrap_or("");
                let explicit_order = group_order_arg(args)?;
                match self
                    .create_trigger_group_serialized(raw_name, explicit_order, actor)
                    .await
                {
                    Ok(c) => Ok(format!(
                        "[ACTION COMPLETED] Created trigger group '{}' (ID: {}, order: {}).",
                        c.name, c.group_id, c.order
                    )),
                    Err(CreateTriggerGroupError::EmptyName) => Err("name is required".into()),
                    Err(CreateTriggerGroupError::DuplicateName { existing_name }) => {
                        Err(format!("A group named '{existing_name}' already exists").into())
                    }
                    Err(CreateTriggerGroupError::EmitFailed(msg)) => Err(msg.into()),
                }
            }
            "rename_trigger_group" => {
                use crate::engine::trigger_group_writes::RenameTriggerGroupError;
                let group_id = required_id(args, "group_id")?;
                let raw_new_name = args["name"].as_str().unwrap_or("");
                match self
                    .rename_trigger_group_serialized(&group_id, raw_new_name, actor)
                    .await
                {
                    Ok(_) => Ok(format!(
                        "[ACTION COMPLETED] Renamed trigger group (ID: {}) to '{}'.",
                        group_id,
                        raw_new_name.trim()
                    )),
                    Err(RenameTriggerGroupError::EmptyName) => Err("name is required".into()),
                    Err(RenameTriggerGroupError::NotFound) => {
                        Err(format!("No group found with ID {group_id}").into())
                    }
                    Err(RenameTriggerGroupError::DuplicateName { existing_name }) => {
                        Err(format!("A group named '{existing_name}' already exists").into())
                    }
                    Err(RenameTriggerGroupError::EmitFailed(msg)) => Err(msg.into()),
                }
            }
            "reorder_trigger_groups" => {
                let ordering = args["ordering"]
                    .as_array()
                    .ok_or("ordering array is required")?;
                let to_change: Vec<(String, i32)> = {
                    let g = self.trigger_groups.read().unwrap();
                    let mut acc = Vec::with_capacity(ordering.len());
                    for entry in ordering {
                        let id = entry.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        let order = entry
                            .get("order")
                            .and_then(|v| v.as_i64())
                            .and_then(|n| i32::try_from(n).ok());
                        let order = order
                            .filter(|_| !id.is_empty())
                            .ok_or("Each ordering entry needs a string id and integer order")?;
                        let current = g
                            .get(id)
                            .ok_or_else(|| format!("Unknown group_id '{id}'"))?;
                        if current.order != order {
                            acc.push((id.to_string(), order));
                        }
                    }
                    acc
                };
                let n = to_change.len();
                for (group_id, order) in to_change {
                    let payload = serde_json::json!({ "group_id": group_id, "order": order });
                    crate::engine::trigger_group_writes::emit_and_apply_group_event(
                        &self.trigger_groups,
                        &self.event_bus,
                        SystemEvent::TriggerGroupReordered {
                            group_id,
                            payload,
                            actor: actor.clone(),
                        },
                    )
                    .await?;
                }
                Ok(format!(
                    "[ACTION COMPLETED] Reordered {} trigger group(s).",
                    n
                ))
            }
            "delete_trigger_group" => {
                let group_id = required_id(args, "group_id")?;
                let group_name = self
                    .trigger_groups
                    .read()
                    .unwrap()
                    .get(&group_id)
                    .map(|group| group.name.clone())
                    .ok_or_else(|| format!("No group found with ID {group_id}"))?;
                let members: Vec<String> = {
                    let configs = self.trigger_configs.read().unwrap();
                    configs
                        .values()
                        .filter(|c| c.group_id.as_deref() == Some(&group_id))
                        .map(|c| c.id.clone())
                        .collect()
                };
                if !members.is_empty() {
                    return Err(format!(
                        "Group '{group_name}' still has {} member trigger(s): {}. \
                         Move them with update_trigger (group_id: null) or delete them, then retry.",
                        members.len(), members.join(", ")
                    ).into());
                }
                let payload = serde_json::json!({ "group_id": group_id });
                crate::engine::trigger_group_writes::emit_and_apply_group_event(
                    &self.trigger_groups,
                    &self.event_bus,
                    SystemEvent::TriggerGroupDeleted {
                        group_id: group_id.clone(),
                        payload,
                        actor,
                    },
                )
                .await?;
                Ok(format!(
                    "[ACTION COMPLETED] Deleted trigger group '{}' (ID: {}).",
                    group_name, group_id
                ))
            }
            _ => Err(format!("Unknown scheduler tool: {}", name).into()),
        }
    }
}

pub(crate) use crate::engine::ports::tools::parse_run_arg;
#[cfg(test)]
pub(crate) use crate::engine::ports::tools::validate_script_path;

fn trigger_description(cron_display: &str, subscriptions: &[EventSubscription]) -> String {
    let event_display = if subscriptions.is_empty() {
        None
    } else {
        Some(
            subscriptions
                .iter()
                .map(|s| s.event_type.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        )
    };
    match (cron_display.is_empty(), event_display) {
        (false, Some(ev)) => format!("schedule '{}' AND event '{}'", cron_display, ev),
        (true, Some(ev)) => format!("event '{}'", ev),
        _ => format!("schedule '{}'", cron_display),
    }
}

fn warning_suffix(warnings: &[String]) -> String {
    if warnings.is_empty() {
        return String::new();
    }
    format!("\n\nWARNING: {}", warnings.join("\nWARNING: "))
}

pub(crate) fn mcp_servers_arg(
    value: Option<&serde_json::Value>,
) -> Result<Option<Vec<String>>, String> {
    match value {
        None => Ok(None),
        Some(serde_json::Value::Null) => Ok(Some(Vec::new())),
        Some(serde_json::Value::String(id)) => Ok(Some(normalize_mcp_servers([id.as_str()]))),
        Some(serde_json::Value::Array(ids)) if ids.iter().all(|v| v.is_string()) => Ok(Some(
            normalize_mcp_servers(ids.iter().filter_map(|v| v.as_str())),
        )),
        Some(_) => Err(
            "Error: 'mcp_servers' must be an array of MCP server ids, e.g. [\"slack\"]".to_string(),
        ),
    }
}

fn clearable_text_arg(args: &serde_json::Value, key: &str) -> Option<Option<String>> {
    let supplied = args.get(key)?;
    Some(
        supplied
            .as_str()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
    )
}

fn on_update_arg(args: &serde_json::Value) -> Result<Option<Vec<EventSubscription>>, String> {
    let Some(supplied) = args.get("on") else {
        return Ok(None);
    };
    parse_on_arg(Some(supplied)).map(Some)
}

fn cron_update_arg(
    args: &serde_json::Value,
    timezone: &str,
) -> Result<Option<ValidatedCron>, String> {
    let Some(supplied) = args.get("cron") else {
        return Ok(None);
    };
    if supplied.is_null() {
        return Ok(Some(ValidatedCron::default()));
    }
    parse_cron_arg(supplied, cron_tz_or_utc(timezone, "update_trigger")).map(Some)
}

fn continue_key_update_arg(
    args: &serde_json::Value,
) -> Result<Option<Option<ContinueKeySpec>>, String> {
    let Some(raw) = args.get("continue_key") else {
        return Ok(None);
    };
    ContinueKeySpec::parse(Some(raw)).map(Some)
}

fn group_order_arg(args: &serde_json::Value) -> Result<Option<i32>, String> {
    match args.get("order").and_then(|v| v.as_i64()) {
        Some(n) => i32::try_from(n)
            .map(Some)
            .map_err(|_| "Error: order is out of range.".to_string()),
        None => Ok(None),
    }
}

pub(crate) fn parse_on_arg(
    value: Option<&serde_json::Value>,
) -> Result<Vec<EventSubscription>, String> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let mut subscriptions = Vec::new();
    let push_string = |out: &mut Vec<EventSubscription>, s: &str| {
        let t = s.trim();
        if !t.is_empty() {
            out.push(EventSubscription {
                event_type: t.to_string(),
                condition: None,
            });
        }
    };
    if let Some(s) = value.as_str() {
        push_string(&mut subscriptions, s);
        return Ok(subscriptions);
    }
    if let Some(obj) = value.as_object() {
        let sub = EventSubscription::from_object_entry(obj).ok_or_else(|| {
            "Error: 'on' object must carry an 'event_type' (and optional 'condition')".to_string()
        })?;
        subscriptions.push(sub);
        return Ok(subscriptions);
    }
    if let Some(arr) = value.as_array() {
        for entry in arr {
            if let Some(s) = entry.as_str() {
                push_string(&mut subscriptions, s);
                continue;
            }
            let Some(obj) = entry.as_object() else {
                return Err(
                    "Error: each entry in 'on' must be an event-type string or a \
                     subscription object {event_type, condition?}"
                        .to_string(),
                );
            };
            let sub = EventSubscription::from_object_entry(obj).ok_or_else(|| {
                "Error: subscription object in 'on' missing 'event_type'".to_string()
            })?;
            subscriptions.push(sub);
        }
        return Ok(subscriptions);
    }
    Err(
        "Error: 'on' must be an event-type string, a subscription object, or an array of either"
            .to_string(),
    )
}

#[cfg(test)]
#[path = "scheduler_tests.rs"]
mod tests;
