use crate::http::ConnectRetry;
use crate::workspace::{BoxError, Workspace};
use crate::{EventsCmd, ThreadsCmd};
use clap::Args;
use lucidos_gateway_stamp::is_plain_target;
pub(crate) use lucidos_gateway_stamp::workspace_operation::ActRequest;
use lucidos_gateway_stamp::workspace_operation::{
    ActBody, ActMethod, ReadKind, ReadRequest, RoutingRequest, WorkspaceOperation, PROTOCOL_HEADER,
    PROTOCOL_VERSION,
};
use serde_json::Value;

pub(crate) fn routed_workspace_name(target: &str) -> Option<&str> {
    let workspace = match target.split_once('@') {
        Some((workspace, remote)) if is_plain_target(remote) => workspace,
        Some(_) => return None,
        None => target,
    };
    is_plain_target(workspace).then_some(workspace)
}

#[derive(Args, Debug, Clone, Default)]
pub(crate) struct Selection {
    /// Routing gateway from `workspaces targets`; defaults to the source gateway.
    #[arg(long, global = true)]
    pub via: Option<String>,
    /// Target workspace, optionally qualified as workspace@remote. A
    /// mutating verb reaches only a machine-made workspace this one created.
    #[arg(long, global = true, visible_alias = "workspace")]
    pub to: Option<String>,
}

impl Selection {
    pub fn active(&self) -> bool {
        self.via.is_some() || self.to.is_some()
    }

    fn for_read(&self, mut read: ReadRequest) -> Result<(Self, ReadRequest), BoxError> {
        let mut route = self.clone();
        if let Some(link) = read
            .thread_id
            .as_deref()
            .and_then(|thread| thread.strip_prefix("thread:"))
        {
            let (workspace, thread) = link
                .split_once('/')
                .ok_or("A thread link must name its workspace and thread.")?;
            if route
                .to
                .as_ref()
                .is_some_and(|to| to != workspace && routed_workspace_name(to) != Some(workspace))
            {
                return Err("The thread link and --to select different workspaces.".into());
            }
            route.to.get_or_insert_with(|| workspace.to_string());
            read.thread_id = Some(thread.to_string());
        }
        if route.active() && route.to.is_none() && read.kind != ReadKind::WorkspaceTargets {
            return Err("Select --to <workspace[@remote]> with --via. Use workspaces targets to discover targets.".into());
        }
        read.path()?;
        Ok((route, read))
    }
}

fn request(
    kind: ReadKind,
    thread: Option<String>,
    params: Vec<(&'static str, String)>,
) -> ReadRequest {
    let mut query = params
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect::<std::collections::BTreeMap<_, _>>();
    query.remove("thread_id");
    ReadRequest {
        kind,
        thread_id: thread,
        query,
    }
}

pub(crate) fn operation(
    ws: &Workspace,
    route: &Selection,
    operation: WorkspaceOperation,
) -> Result<Value, BoxError> {
    let (status, text) = send_operation(ws, route, operation)?;
    if !status.is_success() {
        let outcome = if status.is_client_error() {
            "was refused"
        } else {
            "failed and its outcome may be uncertain"
        };
        return Err(format!("Routed operation {outcome}: HTTP {status}: {text}").into());
    }
    serde_json::from_str(&text).map_err(|_| "The selected workspace returned invalid JSON.".into())
}

/// The status and body of one routed operation, refusals included.
pub(crate) fn send_operation(
    ws: &Workspace,
    route: &Selection,
    operation: WorkspaceOperation,
) -> Result<(reqwest::StatusCode, String), BoxError> {
    if !crate::http::has_origin_token() {
        return Err("Routed operations require a Lucidos-spawned thread's origin token. Keep the caller's source-engine environment; --via never replaces it.".into());
    }
    let url = format!("{}/api/v1/workspace-operations", ws.base_url());
    let response = crate::http::client()?
        .post(&url)
        .json(&RoutingRequest {
            via: route.via.clone(),
            to: route.to.clone(),
            operation,
        })
        .send_with_connect_retry()
        .map_err(|_| "The routed operation did not finish. Its outcome may be uncertain.")?;
    let response = crate::http::require_live_response(response)?;
    let supported = response
        .headers()
        .get(PROTOCOL_HEADER)
        .is_some_and(|version| version == PROTOCOL_VERSION);
    if let Some(note) = crate::http::child_reports_note(response.headers()) {
        eprintln!("{note}");
    }
    let status = response.status();
    let text = response
        .text()
        .map_err(|_| "The operation reply could not be read. Its outcome may be uncertain.")?;
    if !supported && (status.is_success() || matches!(status.as_u16(), 404 | 405)) {
        return Err(
            "Upgrade the caller's source workspace engine to use routed operations.".into(),
        );
    }
    Ok((status, text))
}

pub(crate) const ACT_TARGET: &str = "An act reaches only a machine-made workspace this one created, on this gateway. Select it with --workspace <name>, with no @remote and no --via.";

/// The routed act's reply, or the refusal that stopped it before it ran.
/// `NotOwner` means this workspace did not create the target. `Refused` is
/// any other client error, such as a gateway that does not serve the target.
/// Each refusal holds `HTTP <status>: <body>`.
pub(crate) enum OwnerAct {
    Done(Value),
    NotOwner(String),
    Refused(String),
}

/// Run one act in `workspace` as its owning agent.
pub(crate) fn act_as_owner(
    ws: &Workspace,
    workspace: &str,
    request: ActRequest,
) -> Result<OwnerAct, BoxError> {
    if !is_plain_target(workspace) {
        return Err(ACT_TARGET.into());
    }
    request.resolve()?;
    let route = Selection {
        via: None,
        to: Some(workspace.to_owned()),
    };
    let (status, text) = send_operation(ws, &route, WorkspaceOperation::Act { request })?;
    let reply = serde_json::from_str::<Value>(&text).ok();
    if status.is_client_error() {
        let detail = format!("HTTP {status}: {text}");
        let not_owner = status == reqwest::StatusCode::FORBIDDEN
            && reply.as_ref().is_some_and(|body| {
                body["reason"] == lucidos_gateway_stamp::workspace_operation::NOT_OWNING_AGENT
            });
        return Ok(if not_owner {
            OwnerAct::NotOwner(detail)
        } else {
            OwnerAct::Refused(detail)
        });
    }
    if !status.is_success() {
        return Err(format!(
            "Routed act failed and its outcome may be uncertain: HTTP {status}: {text}"
        )
        .into());
    }
    let reply = reply.ok_or("The selected workspace returned invalid JSON.")?;
    if reply["success"] == Value::Bool(false) {
        return Ok(OwnerAct::Refused(format!("HTTP {status}: {text}")));
    }
    Ok(OwnerAct::Done(reply))
}

/// Run one closed act. With a selected workspace it travels as a routed
/// operation, which the target runs as its owning agent. Without one it calls
/// this workspace's own handler for the same action.
pub(crate) fn act(
    ws: &Workspace,
    route: &Selection,
    request: ActRequest,
) -> Result<Value, BoxError> {
    let resolved = request.resolve()?;
    if route.active() {
        let Some(workspace) = route.to.as_deref().filter(|_| route.via.is_none()) else {
            return Err(ACT_TARGET.into());
        };
        return match act_as_owner(ws, workspace, request)? {
            OwnerAct::Done(reply) => Ok(reply),
            OwnerAct::NotOwner(detail) | OwnerAct::Refused(detail) => {
                Err(format!("Routed act was refused: {detail}").into())
            }
        };
    }
    let mut url = reqwest::Url::parse(&ws.base_url())?;
    url.set_path(&resolved.path);
    if !resolved.query.is_empty() {
        url.query_pairs_mut().extend_pairs(&resolved.query);
    }
    let client = crate::http::client()?;
    let (method, builder) = match resolved.method {
        ActMethod::Get => ("GET", client.get(url.clone())),
        ActMethod::Post => ("POST", client.post(url.clone())),
        ActMethod::Put => ("PUT", client.put(url.clone())),
        ActMethod::Delete => ("DELETE", client.delete(url.clone())),
    };
    let builder = match resolved.body {
        ActBody::Empty => builder,
        ActBody::Json(body) => builder.json(&body),
        ActBody::Bytes(bytes) => builder
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(bytes),
    };
    let text = crate::http::send_expect_success(method, url.as_str(), builder)?;
    Ok(if text.trim().is_empty() {
        serde_json::json!({ "ok": true })
    } else {
        serde_json::from_str(&text).unwrap_or(Value::String(text))
    })
}

pub(crate) fn print_act(
    ws: &Workspace,
    route: &Selection,
    request: ActRequest,
) -> Result<(), BoxError> {
    println!("{}", serde_json::to_string(&act(ws, route, request)?)?);
    Ok(())
}

/// The act a `preferences` verb names in another workspace. A per-device
/// value belongs to the owner's devices, so it stays out of reach.
pub(crate) fn preference_act(
    action: crate::generated::PreferencesCmd,
) -> Result<ActRequest, BoxError> {
    use crate::generated::PreferencesCmd;
    Ok(match action {
        PreferencesCmd::Get { device_id: None } => ActRequest::PreferencesGet,
        PreferencesCmd::Set {
            key,
            value,
            device_id: None,
        } => ActRequest::PreferenceSet { key, value },
        PreferencesCmd::Reset { key } => ActRequest::PreferenceReset { key },
        PreferencesCmd::Get { .. } | PreferencesCmd::Set { .. } => {
            return Err(
                "A per-device preference stays on the owner's devices: drop --device-id.".into(),
            )
        }
    })
}

/// The act a generated `permissions` verb names in another workspace.
pub(crate) fn permission_act(
    action: crate::generated::PermissionsCmd,
) -> Result<ActRequest, BoxError> {
    use crate::generated::PermissionsCmd;
    Ok(match action {
        PermissionsCmd::List { all } => ActRequest::PermissionsList {
            all: all.unwrap_or(false),
        },
        PermissionsCmd::Revoke { permission_id } => ActRequest::PermissionRevoke { permission_id },
        PermissionsCmd::Batch { .. } => {
            return Err("A batch goes to your own owner. Answer cards in --workspace with `threads answer` or `threads dismiss`.".into())
        }
    })
}

/// Add one standing coding-agent grant, keeping every rule already there.
pub(crate) fn grant_standing(
    ws: &Workspace,
    route: &Selection,
    pattern: &str,
) -> Result<(), BoxError> {
    let pattern = pattern.trim();
    if pattern.is_empty() || pattern.contains('\n') {
        return Err("--pattern takes one grant rule, such as Bash(python3:*).".into());
    }
    let current = act(ws, route, ActRequest::StandingGrantsGet)?;
    let contents = current["contents"]
        .as_str()
        .ok_or("The workspace returned no standing grants.")?;
    if contents.lines().any(|line| line.trim() == pattern) {
        println!(
            "{}",
            serde_json::json!({ "granted": pattern, "already": true })
        );
        return Ok(());
    }
    let mut updated = contents.trim_end().to_owned();
    if !updated.is_empty() {
        updated.push('\n');
    }
    updated.push_str(pattern);
    updated.push('\n');
    act(
        ws,
        route,
        ActRequest::StandingGrantsSet { contents: updated },
    )?;
    println!(
        "{}",
        serde_json::json!({ "granted": pattern, "already": false })
    );
    Ok(())
}

pub(crate) fn read_value(
    ws: &Workspace,
    route: &Selection,
    read: ReadRequest,
) -> Result<Value, BoxError> {
    let (route, read) = route.for_read(read)?;
    if route.active() || read.kind == ReadKind::WorkspaceTargets {
        return operation(ws, &route, WorkspaceOperation::Read { request: read });
    }
    let url = format!("{}{}", ws.base_url(), read.path()?);
    let text = crate::http::send_expect_success(
        "GET",
        &url,
        crate::http::client()?.get(&url).query(&read.query_pairs()?),
    )?;
    Ok(serde_json::from_str(&text)?)
}

fn print_read(ws: &Workspace, route: &Selection, read: ReadRequest) -> Result<(), BoxError> {
    println!("{}", serde_json::to_string(&read_value(ws, route, read)?)?);
    Ok(())
}

pub(crate) fn targets(ws: &Workspace, via: Option<String>) -> Result<(), BoxError> {
    print_read(
        ws,
        &Selection { via, to: None },
        request(ReadKind::WorkspaceTargets, None, Vec::new()),
    )
}

pub(crate) fn outgoing_pairings(ws: &Workspace) -> Result<Vec<String>, BoxError> {
    let directory = read_value(
        ws,
        &Selection::default(),
        request(ReadKind::WorkspaceTargets, None, Vec::new()),
    )?;
    Ok(directory["outgoing"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| g["name"].as_str().map(str::to_string))
        .collect())
}

fn liveness(ws: &Workspace, route: &Selection, thread: Option<&str>) {
    let Some(thread) = thread else {
        return;
    };
    if let Ok(value) = read_value(
        ws,
        route,
        request(ReadKind::ThreadLiveness, Some(thread.into()), Vec::new()),
    ) {
        if let Some(line) = crate::events::liveness_header_line(&value) {
            eprintln!("{line}");
        }
    }
}

pub(crate) fn threads(
    ws: &Workspace,
    route: &Selection,
    action: &ThreadsCmd,
) -> Result<(), BoxError> {
    let read = match action {
        ThreadsCmd::Get { thread } | ThreadsCmd::Messages { thread } => {
            let kind = match action {
                ThreadsCmd::Get { .. } => ReadKind::ThreadSummary,
                _ => ReadKind::ThreadMessages,
            };
            liveness(ws, route, Some(thread));
            request(kind, Some(thread.clone()), Vec::new())
        }
        ThreadsCmd::Liveness { ids: Some(ids), .. } => {
            request(ReadKind::ThreadsLiveness, None, vec![("ids", ids.clone())])
        }
        ThreadsCmd::Liveness { thread, .. } => {
            request(ReadKind::ThreadLiveness, thread.clone(), Vec::new())
        }
        ThreadsCmd::List { active, status, source, parent, parents, my_children, has_draft, change_state, .. }
        | ThreadsCmd::Count { active, status, source, parent, parents, my_children, has_draft, change_state } => {
            if *my_children { return Err("Routed reads need an explicit --parent in the target workspace, not --my-children from the source.".into()); }
            let (kind, limit) = match action { ThreadsCmd::List { limit, .. } => (ReadKind::Threads, *limit), _ => (ReadKind::ThreadsCount, None) };
            request(kind, None, crate::threads::build_query_params(&crate::threads::ListFilters {
                active: active.then_some(true), status, source: source.as_deref(), limit, parent: parent.clone(), parents: parents.as_deref(),
                has_draft: *has_draft, change_state: change_state.clone(),
            }))
        }
        ThreadsCmd::Archive { thread } if thread == "current" => {
            return Err("--thread current names this thread, not one in --workspace. Pass the target thread's uuid.".into());
        }
        ThreadsCmd::Archive { thread } => return print_act(ws, route, ActRequest::ThreadArchive { thread_id: thread.clone() }),
        ThreadsCmd::FollowUp { thread, message, urgent, .. } => return print_act(ws, route, ActRequest::ThreadFollowUp {
            thread_id: thread.clone(), message: message.clone(), urgent: *urgent,
        }),
        ThreadsCmd::Cancel { .. } | ThreadsCmd::Continue { .. } | ThreadsCmd::Answer { .. } | ThreadsCmd::Dismiss { .. } => {
            return print_act(ws, route, thread_act(action).expect("a thread act"));
        }
        _ => return Err("A routed thread verb is get, messages, liveness, list, count, archive, cancel, continue, follow-up, answer or dismiss. Other thread verbs stay on the source workspace.".into()),
    };
    print_read(ws, route, read)
}

/// The closed act a thread verb names, for the verbs that are acts in every
/// workspace.
pub(crate) fn thread_act(action: &ThreadsCmd) -> Option<ActRequest> {
    Some(match action {
        ThreadsCmd::Cancel { thread } => ActRequest::ThreadCancel {
            thread_id: thread.clone(),
        },
        ThreadsCmd::Continue { thread } => ActRequest::ThreadContinue {
            thread_id: thread.clone(),
        },
        ThreadsCmd::Answer {
            thread,
            tool_use_id,
            option,
            text,
        } => ActRequest::CardAnswer {
            thread_id: thread.clone(),
            tool_use_id: tool_use_id.clone(),
            option_id: option.clone(),
            text: text.clone(),
        },
        ThreadsCmd::Dismiss {
            thread,
            tool_use_id,
        } => ActRequest::CardDismiss {
            thread_id: thread.clone(),
            tool_use_id: tool_use_id.clone(),
        },
        _ => return None,
    })
}

pub(crate) fn events(
    ws: &Workspace,
    route: &Selection,
    action: &EventsCmd,
) -> Result<(), BoxError> {
    let read = match action {
        EventsCmd::Query { event_type, types, thread_ids, since, until, before_event_id, after_event_id, after_sequence, through_sequence, event_id, thread_id, after_restore, limit } => {
            liveness(ws, route, thread_id.as_deref());
            let filters = crate::events::QueryFilters {
                event_types: types.as_deref(), thread_ids: thread_ids.as_deref(),
                event_type: event_type.as_deref(), since: since.as_deref(), until: until.as_deref(),
                before_event_id: before_event_id.as_deref(), after_event_id: after_event_id.as_deref(),
                after_sequence: *after_sequence, through_sequence: *through_sequence,
                event_id: event_id.as_deref(),
                thread_id: thread_id.as_deref(), after_restore: *after_restore, limit: *limit,
            };
            let read = request(ReadKind::Events, thread_id.clone(), crate::events::build_query_params(&filters));
            if filters.needs_envelope() {
                return crate::events::print_event_query_envelope(read_value(ws, route, read)?, &filters);
            }
            read
        }
        EventsCmd::Count { event_type, since, until, thread_id } => {
            liveness(ws, route, thread_id.as_deref());
            request(ReadKind::EventsCount, thread_id.clone(), crate::events::build_count_params(&crate::events::CountFilters {
                event_type: event_type.as_deref(), since: since.as_deref(), until: until.as_deref(), thread_id: thread_id.as_deref(),
            }))
        }
        EventsCmd::ProjectionCheckpoint => return Err("Projection checkpoints require a local trigger.".into()),
        EventsCmd::Emit { .. } => return Err("Remote event emission is not a routed operation. Routing permits event reads and counts only.".into()),
    };
    print_read(ws, route, read)
}

pub(crate) fn ladder(
    ws: &Workspace,
    route: &Selection,
    surface: Option<crate::CliLadderSurface>,
    thread: Option<String>,
    json: bool,
) -> Result<(), BoxError> {
    if route.active() && surface.is_none() && thread.is_none() {
        return Err("A routed ladder read needs --thread <target thread> or --surface <surface>; the source thread is never substituted.".into());
    }
    let params = surface
        .map(|surface| vec![("surface", surface.as_wire().to_string())])
        .unwrap_or_default();
    let body = read_value(
        ws,
        route,
        request(ReadKind::IntelligenceLadder, thread, params),
    )?;
    crate::intelligence_ladder::print_body(body, json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    #[test]
    fn read_selectors_parse_after_the_subcommand_without_changing_the_source() {
        let cli = crate::Cli::try_parse_from([
            "lucidos",
            "threads",
            "messages",
            "--via",
            "routing-gateway",
            "--to",
            "target@cloud",
            "--thread",
            "thread-1",
        ])
        .unwrap();
        let crate::Command::Threads {
            routing,
            action: ThreadsCmd::Messages { thread },
        } = cli.command
        else {
            panic!()
        };
        assert_eq!(routing.via.as_deref(), Some("routing-gateway"));
        assert_eq!(routing.to.as_deref(), Some("target@cloud"));
        assert_eq!(thread, "thread-1");
    }
    #[test]
    fn links_supply_names_but_cannot_override_an_explicit_target() {
        let route = Selection {
            via: Some("routing-gateway".into()),
            to: Some("target@cloud".into()),
        };
        let read = request(
            ReadKind::ThreadMessages,
            Some("thread:other/thread-1".into()),
            Vec::new(),
        );
        assert!(route.for_read(read).is_err());
        let read = request(
            ReadKind::ThreadMessages,
            Some("thread:target/thread-1".into()),
            Vec::new(),
        );
        let (route, read) = route.for_read(read).unwrap();
        assert_eq!(route.to.as_deref(), Some("target@cloud"));
        assert_eq!(read.thread_id.as_deref(), Some("thread-1"));
    }

    #[test]
    fn a_qualified_link_selects_its_remote_target() {
        let read = request(
            ReadKind::ThreadMessages,
            Some("thread:target@cloud/thread-1".into()),
            Vec::new(),
        );
        let (route, read) = Selection::default().for_read(read).unwrap();
        assert_eq!(route.to.as_deref(), Some("target@cloud"));
        assert_eq!(read.thread_id.as_deref(), Some("thread-1"));
    }

    #[test]
    fn invalid_routed_target_prefix_cannot_match_a_thread_link() {
        let route = Selection {
            via: None,
            to: Some("target@cloud/not-a-name".into()),
        };
        let read = request(
            ReadKind::ThreadMessages,
            Some("thread:target/thread-1".into()),
            Vec::new(),
        );
        assert!(route.for_read(read).is_err());
    }
}
