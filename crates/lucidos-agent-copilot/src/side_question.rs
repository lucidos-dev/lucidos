//! Read-only side questions on a Copilot thread via `sessions.fork` with zero
//! tools enabled and `DenyAllHandler` defense-in-depth (ADR 0881).

use std::sync::Arc;
use std::time::Duration;

use copilot_sdk::handler::DenyAllHandler;
use copilot_sdk::rpc::SessionsForkRequest;
use copilot_sdk::session_events::{
    AssistantMessageData, AssistantMessageDeltaData, AssistantUsageData, SessionErrorData,
    SessionEventType,
};
use copilot_sdk::subscription::RecvErrorKind;
use copilot_sdk::{
    CapiSessionOptions, Client, ClientMode, MessageOptions, ResumeSessionOptions, SessionId,
    SystemMessageConfig,
};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{load_copilot_auth, LucidosGitHubTokenProvider};
use crate::engine::side_question_policy::{
    side_question_timeout_message, SIDE_QUESTION_INSTRUCTIONS,
};
use crate::engine::thread_events::billing_provider::{
    BillingAttribution, BillingEvidenceSource, BillingProvider,
};
use crate::engine::types::ChatImage;
use crate::engine::ApiUsage;
use crate::managed;
use crate::models::{self, FUSION_MODEL_ID};
use crate::profile::{build_spawn_command, disabled_copilot_sandbox, CopilotProfile};
use crate::runtime::agent_runtime::{SessionCopyCost, SessionCopyReply, SpawnArgs};
use crate::runtime::spawn_env::{
    graceful_kill_child_process_group, spawn_below_engine, StderrTail, GROUP_TEARDOWN_GRACE,
};
use crate::runtime_driver::{chat_images_to_attachments, fusion_tier_for_effort};
use crate::usage;

type Error = Box<dyn std::error::Error + Send + Sync>;

struct CopyProfileGuard(CopilotProfile);

impl Drop for CopyProfileGuard {
    fn drop(&mut self) {
        self.0.remove_profile_dir();
    }
}

/// Fork the thread's Copilot session and ask `question` with every tool off.
pub async fn ask_side_question(
    pool: &PgPool,
    args: SpawnArgs<'_>,
    question: &str,
    images: &[ChatImage],
    deadline: tokio::time::Instant,
) -> Result<SessionCopyReply, Error> {
    ask_side_question_in_root(pool, args, question, images, deadline, None).await
}

pub(crate) async fn ask_side_question_in_root(
    pool: &PgPool,
    args: SpawnArgs<'_>,
    question: &str,
    images: &[ChatImage],
    deadline: tokio::time::Instant,
    managed_root_override: Option<&std::path::Path>,
) -> Result<SessionCopyReply, Error> {
    let parent_session_id = args
        .resume_session_id
        .ok_or("This thread has no Copilot session to ask yet")?;
    let root = match managed_root_override {
        Some(path) => path.to_path_buf(),
        None => managed::root().map_err(|error| error.describe("Copilot"))?,
    };
    let binary = managed::resolve_for_turn(&root, args.binary_override)
        .map_err(|error| error.describe("Copilot"))?;
    let auth = load_copilot_auth(pool).await?;
    let model = args
        .model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(FUSION_MODEL_ID)
        .to_string();
    models::validate_copilot_model_id(&model)?;
    let effort = models::validate_copilot_effort(Some(&model), args.reasoning_effort)?;
    let fusion_tier = if model == FUSION_MODEL_ID {
        let effective = effort.as_deref().unwrap_or("medium");
        if let Some(reason) = crate::model_discovery::fusion_tier_entitlement_error(effective) {
            return Err(reason.into());
        }
        Some(fusion_tier_for_effort(effort.as_deref())?)
    } else {
        None
    };

    let copy_id = Uuid::new_v4();
    let profile = CopilotProfile::prepare(
        &root,
        args.workspace_path,
        args.thread_id,
        Some(copy_id),
        None,
    )?;
    let _guard = CopyProfileGuard(CopilotProfile {
        profile_dir: profile.profile_dir.clone(),
        state_dir: profile.state_dir.clone(),
    });

    let (mut cmd, secrets) = build_spawn_command(
        &binary.path,
        &profile,
        &args,
        &args.sandbox,
        None,
        auth.enterprise_domain.as_deref(),
        &auth.oauth_token,
    )?;

    let mut child = spawn_below_engine(&mut cmd)?;
    let child_pid = child.id();
    let stdin = child
        .stdin
        .take()
        .ok_or("Failed to capture Copilot stdin")?;
    let stdout = child
        .stdout
        .take()
        .ok_or("Failed to capture Copilot stdout")?;
    let stderr = child.stderr.take().map(|s| StderrTail::spawn(s, secrets));

    let outcome = async {
        let client = Client::from_streams(
            ClientMode::CodingAgent,
            stdout,
            stdin,
            args.worktree_path.to_path_buf(),
        )
        .map_err(|e| format!("Failed to attach Copilot client for side question: {e}"))?;

        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Ok::<_, Error>((
                Err(side_question_timeout_message("Copilot").to_string()),
                None,
                None,
            ));
        }

        tokio::time::timeout(remaining, client.verify_protocol_version())
            .await
            .map_err(|_| side_question_timeout_message("Copilot").to_string())?
            .map_err(|e| format!("Copilot handshake failed during side question: {e}"))?;

        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let fork = tokio::time::timeout(
            remaining,
            client.rpc().sessions().fork(SessionsForkRequest {
                name: Some("side-question".to_string()),
                session_id: SessionId::new(parent_session_id),
                to_event_id: None,
            }),
        )
        .await
        .map_err(|_| side_question_timeout_message("Copilot").to_string())?
        .map_err(|e| format!("Copilot failed to fork session for side question: {e}"))?;

        let has_fusion_tier = fusion_tier.is_some();
        let capi_opts = match fusion_tier {
            Some(tier) => CapiSessionOptions::new()
                .with_enabled(true)
                .with_fusion_tier(tier),
            None => CapiSessionOptions::new().with_enabled(true),
        };
        let token_provider = Arc::new(LucidosGitHubTokenProvider::new(pool.clone()));

        let mut opts = ResumeSessionOptions::new(fork.session_id.clone())
            .with_model(&model)
            .with_working_directory(args.worktree_path)
            .with_config_directory(&profile.state_dir)
            .with_enable_config_discovery(false)
            .with_tools(|t| t.with_available_tools(Vec::<String>::new()))
            .with_system_message(
                SystemMessageConfig::new()
                    .with_mode("append")
                    .with_content(SIDE_QUESTION_INSTRUCTIONS),
            )
            .with_github(|g| g.with_token_provider(token_provider).with_capi(capi_opts))
            .with_hooks(|h| {
                h.with_enable_repository_hooks(false)
                    .with_enable_host_hooks(false)
            })
            .with_permissions(|p| {
                p.with_sandbox(disabled_copilot_sandbox())
                    .with_on_request(Arc::new(DenyAllHandler))
            });
        if !has_fusion_tier {
            if let Some(ref eff) = effort {
                opts = opts.with_inference(|inf| inf.with_reasoning_effort(eff.clone()));
            }
        }

        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let session = tokio::time::timeout(remaining, client.resume_session(opts))
            .await
            .map_err(|_| side_question_timeout_message("Copilot").to_string())?
            .map_err(|e| format!("Copilot failed to resume forked session: {e}"))?;

        let mut sub = session.subscribe();
        let mut msg = MessageOptions::new(question);
        msg.attachments = chat_images_to_attachments(images);
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        tokio::time::timeout(remaining, session.send(msg))
            .await
            .map_err(|_| side_question_timeout_message("Copilot").to_string())?
            .map_err(|e| format!("Copilot failed to send side question: {e}"))?;

        let mut text = String::new();
        let mut saw_delta = false;
        let mut last_error: Option<String> = None;
        let mut total_usage = ApiUsage::default();
        let mut saw_usage = false;
        let mut last_model: Option<String> = None;

        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                let _ = session.abort().await;
                return Ok((
                    Err(side_question_timeout_message("Copilot").to_string()),
                    last_model,
                    saw_usage.then_some(total_usage),
                ));
            }
            match tokio::time::timeout(remaining, sub.recv()).await {
                Ok(Ok(ev)) => match ev.parsed_type() {
                    SessionEventType::AssistantMessageDelta => {
                        if let Some(d) = ev.typed_data::<AssistantMessageDeltaData>() {
                            if !d.delta_content.is_empty() {
                                saw_delta = true;
                                text.push_str(&d.delta_content);
                            }
                        }
                    }
                    SessionEventType::AssistantMessage => {
                        if let Some(m) = ev.typed_data::<AssistantMessageData>() {
                            if !saw_delta && !m.content.is_empty() {
                                text.push_str(&m.content);
                            }
                        }
                    }
                    SessionEventType::AssistantUsage => {
                        if let Some(u) = ev.typed_data::<AssistantUsageData>() {
                            saw_usage = true;
                            usage::accumulate_api_usage(&mut total_usage, &u);
                            if let Some(m) = usage::usage_model_name(&u) {
                                last_model = Some(m);
                            }
                        }
                    }
                    SessionEventType::SessionError => {
                        if let Some(err) = ev.typed_data::<SessionErrorData>() {
                            last_error = Some(err.message);
                        }
                    }
                    SessionEventType::SessionIdle => break,
                    _ => {}
                },
                Ok(Err(err)) => match err.kind() {
                    RecvErrorKind::Lagged(_) => continue,
                    _ => {
                        if text.is_empty() && last_error.is_none() {
                            last_error = Some("Copilot exited before it answered".to_string());
                        }
                        break;
                    }
                },
                Err(_) => {
                    let _ = session.abort().await;
                    return Ok((
                        Err(side_question_timeout_message("Copilot").to_string()),
                        last_model,
                        saw_usage.then_some(total_usage),
                    ));
                }
            }
        }

        let answer = match last_error {
            Some(err) if text.trim().is_empty() => Err(err),
            _ if text.trim().is_empty() => Err("Copilot returned an empty answer".to_string()),
            _ => Ok(text),
        };
        Ok((answer, last_model, saw_usage.then_some(total_usage)))
    }
    .await;

    if let Some(pid) = child_pid {
        graceful_kill_child_process_group(pid, GROUP_TEARDOWN_GRACE).await;
    }
    let _ = child.kill().await;
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    if let Some(stderr) = stderr {
        let tail = stderr.finish().await;
        if !tail.is_empty() {
            crate::log_legacy!("[Copilot] side question stderr: {}", tail);
        }
    }

    let (answer, reported_model, usage_opt) = outcome?;
    Ok(SessionCopyReply {
        answer,
        model: reported_model.or(Some(model)),
        cost: SessionCopyCost::Cli {
            usage: usage_opt,
            billing: BillingAttribution::known(
                BillingProvider::GithubCopilot,
                BillingEvidenceSource::CopilotAccount,
            ),
        },
    })
}
