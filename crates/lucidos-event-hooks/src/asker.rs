use std::borrow::Cow;
use std::path::Path;
use std::sync::{Arc, Weak};

use lucidos_core::core::agent_sandbox::{
    exact_write_scope_guidance, ExactWriteScopeUnavailable, Sandbox,
};
use lucidos_core::core::event_hooks::{
    effective_timeout, ArmedHook, EventHookAsker, HookAsk, HookChoice, HookChoiceContext,
    HookDefinition, HookListing, HookVerdict, ObservingPreflight, PendingEvent, Refusal,
    RefusalCause, HOOK_CHOICE_LIMIT, HOOK_CHOICE_QUERY_LIMIT,
};
use lucidos_core::core::event_subscription::EventSubscription;
use lucidos_engine::engine::LucidosEngine;
use serde_json::Value;
use tokio::sync::watch;

use crate::staged::{clear_stale, StagedHook};
use crate::{run_hook, Confinement, HookAnswer, HookInput};

pub struct WorkspaceHookAsker {
    engine: Weak<LucidosEngine>,
    serving: watch::Receiver<bool>,
    choice_slots: tokio::sync::Semaphore,
    preflight_slots: tokio::sync::Semaphore,
}

impl WorkspaceHookAsker {
    pub fn new(engine: &Arc<LucidosEngine>, serving: watch::Receiver<bool>) -> Self {
        clear_stale(engine.workspace_path());
        Self {
            engine: Arc::downgrade(engine),
            serving,
            choice_slots: tokio::sync::Semaphore::new(4),
            preflight_slots: tokio::sync::Semaphore::new(4),
        }
    }
}

async fn change_context(engine: &LucidosEngine, pending: &PendingEvent) -> Option<Value> {
    let is_apply = match pending.event_type.as_str() {
        "ChangeProposed" => false,
        "ChangeApplyRequested" => true,
        _ => return None,
    };
    let repo_root = Path::new(pending.payload["repo_root"].as_str()?);
    let branch_name = pending.payload["branch_name"].as_str()?;
    let thread_id = pending.payload["thread_id"].as_str()?.parse().ok()?;
    let kind =
        lucidos_engine::engine::change_ops::load_apply_kind_context(engine.pool(), Some(thread_id))
            .await
            .kind;
    let rev = pending.payload["snapshot_sha"]
        .as_str()
        .or_else(|| pending.payload["commit_sha"].as_str());
    let marker = match rev {
        Some(sha) => {
            lucidos_core::engine::git_ops::plan_marker_snapshot_at_commit(
                engine.pool(),
                repo_root,
                branch_name,
                sha,
            )
            .await
        }
        None => engine.plan_marker_snapshot(repo_root, branch_name).await,
    };
    let files: Option<Vec<String>> = serde_json::from_value(pending.payload["files"].clone()).ok();
    let landing_files =
        if files.is_none() && is_apply && pending.payload.get("snapshot_sha").is_none() {
            engine.landing_files(repo_root, branch_name).await
        } else {
            files
        };
    Some(lucidos_engine::engine::change_ops::change_plan_context(
        kind,
        &marker,
        landing_files.as_deref(),
    ))
}

fn unavailable_refusal(reason: String) -> Refusal {
    Refusal::new(RefusalCause::Unavailable, reason, None)
}

async fn mask_refusal(pool: &sqlx::PgPool, slug: &str, refusal: &mut Refusal) {
    match lucidos_engine::engine::engine_impl::stored_secret_values(pool).await {
        Ok(secrets) => {
            refusal.mask_text(|text| lucidos_core::core::redact_subprocess_output(text, &secrets));
        }
        Err(_) => {
            refusal.reason = match refusal.cause {
                RefusalCause::Changed => format!(
                    "The hook '{slug}' changed or is no longer valid. The owner arms it again or disarms it."
                ),
                _ => format!("The hook '{slug}' could not be asked."),
            };
            refusal.detail = None;
            refusal.reenter_prompt = None;
            refusal.action = None;
        }
    }
}

#[async_trait::async_trait]
impl EventHookAsker for WorkspaceHookAsker {
    async fn preflight_observing(
        &self,
        hook: &ArmedHook,
        pending: &PendingEvent,
    ) -> ObservingPreflight {
        let Some(engine) = self.engine.upgrade() else {
            return ObservingPreflight::Matches;
        };
        let Ok(slot) = self.preflight_slots.acquire().await else {
            return ObservingPreflight::Matches;
        };
        let workspace = engine.workspace_path().to_path_buf();
        let slug = hook.slug.clone();
        let expected_hash = hook.content_hash.clone();
        let inspected = tokio::task::spawn_blocking(move || {
            inspect_observing_hook(&workspace, &slug, &expected_hash)
        })
        .await;
        drop(slot);
        match inspected {
            Ok(Ok(definition)) => {
                if condition_matches(&definition, pending) {
                    ObservingPreflight::Matches
                } else {
                    ObservingPreflight::Skipped
                }
            }
            Ok(Err(mut refusal)) => {
                mask_refusal(engine.pool(), &hook.slug, &mut refusal).await;
                ObservingPreflight::Changed(refusal.reason)
            }
            Err(_) => ObservingPreflight::Matches,
        }
    }

    async fn ask(&self, ask: HookAsk<'_>) -> HookVerdict {
        let slug = ask.hook.slug.as_str();
        let unavailable = |why: String| {
            HookVerdict::Refused(unavailable_refusal(format!(
                "The hook '{slug}' could not be asked: {why}"
            )))
        };
        let Some(engine) = self.engine.upgrade() else {
            return unavailable("the engine is stopping.".to_string());
        };
        let workspace = engine.workspace_path();
        let (staged, definition) = match checked_copy(workspace, ask.hook) {
            Ok(checked) => checked,
            Err(mut refusal) => {
                mask_refusal(engine.pool(), slug, &mut refusal).await;
                return HookVerdict::Refused(refusal);
            }
        };
        if !condition_matches(&definition, ask.pending) {
            return HookVerdict::Skipped;
        }
        if self
            .serving
            .clone()
            .wait_for(|serving| *serving)
            .await
            .is_err()
        {
            return unavailable("the engine stopped before it served.".to_string());
        }
        let arguments = crate::input::declared_args(
            ask.arguments,
            definition.arguments.keys().map(String::as_str),
        );
        let creations = crate::input::declared_creations(
            ask.arguments,
            slug,
            definition
                .arguments
                .iter()
                .map(|(name, argument)| (name.as_str(), argument)),
        );
        let replies = crate::input::declared_replies(
            ask.arguments,
            slug,
            definition.arguments.keys().map(String::as_str),
        );
        let mut pending = Cow::Borrowed(ask.pending);
        if pending.payload.get("change_context").is_none() {
            if let Some(context) = change_context(&engine, &pending).await {
                pending.to_mut().payload["change_context"] = context;
            }
        }
        let input = match HookInput::read(engine.pool(), &pending, &arguments, &creations, &replies)
            .await
        {
            Ok(input) => input,
            Err(e) => {
                let mut refusal =
                    unavailable_refusal(format!("The hook '{slug}' could not be asked: {e}"));
                mask_refusal(engine.pool(), slug, &mut refusal).await;
                return HookVerdict::Refused(refusal);
            }
        };
        let sandbox = match Sandbox::resolve(engine.pool(), workspace).await {
            Ok(sandbox) => sandbox,
            Err(e) => {
                let mut refusal = unavailable_refusal(format!(
                    "The hook '{slug}' could not be asked: its sandbox could not be set up: {e}"
                ));
                mask_refusal(engine.pool(), slug, &mut refusal).await;
                return HookVerdict::Refused(refusal);
            }
        };
        let env = engine
            .build_event_hook_env_vars(ask.chain_depth, slug)
            .await;
        let confinement = Confinement {
            sandbox: &sandbox,
            python: engine.python_runtime.as_ref(),
            env: &env,
        };
        let hook_dir = staged.root().join(slug);
        let started = tokio::time::Instant::now();
        let answer = run_hook(
            workspace,
            &hook_dir,
            slug,
            &definition,
            &input,
            &confinement,
        )
        .await;
        let needs_suggestions = matches!(&answer, HookAnswer::NeedsInput { choices: None, .. });
        let mut verdict = verdict_of(&definition, answer);
        if let HookVerdict::NeedsInput {
            argument,
            choices,
            label,
            create_label,
            ..
        } = &mut verdict
        {
            let mask =
                |text: &str| lucidos_core::core::redact_subprocess_output(text, &input.secrets);
            *label = mask(label);
            *create_label = create_label.as_ref().map(|label| mask(label));
            if ask.can_answer && needs_suggestions {
                let remaining =
                    effective_timeout(definition.timeout_secs).saturating_sub(started.elapsed());
                let context = HookChoiceContext {
                    text: pending.payload["text"]
                        .as_str()
                        .or_else(|| pending.payload["prompt"].as_str())
                        .unwrap_or_default(),
                    event_type: &pending.event_type,
                    thread_id: pending.payload["thread_id"].as_str().unwrap_or_default(),
                };
                let suggestions = self.choices(ask.hook, argument, "", Some(context));
                if let Ok(Ok(top)) = tokio::time::timeout(remaining, suggestions).await {
                    choices.extend(top.into_iter().take(8));
                }
            }
        }
        verdict
    }

    async fn choices(
        &self,
        hook: &ArmedHook,
        name: &str,
        query: &str,
        context: Option<HookChoiceContext<'_>>,
    ) -> Result<Vec<HookChoice>, String> {
        if query.len() > HOOK_CHOICE_QUERY_LIMIT {
            return Err("The choices query is too long.".into());
        }
        let _slot = self
            .choice_slots
            .try_acquire()
            .map_err(|_| "Hook choices are busy. Try again.")?;
        let engine = self.engine.upgrade().ok_or("The engine is stopping.")?;
        let workspace = engine.workspace_path();
        let (staged, definition) = checked_copy(workspace, hook).map_err(|e| e.reason)?;
        let argument = definition
            .arguments
            .get(name)
            .ok_or("This argument is not declared.")?;
        let Some(script) = argument.choices_script.as_deref() else {
            return Ok(Vec::new());
        };
        let sandbox = Sandbox::resolve(engine.pool(), workspace)
            .await
            .map_err(|e| e.to_string())?
            .for_hook_choices()
            .await
            .map_err(choices_scope_failure)?;
        let env = engine.build_event_hook_choices_env_vars().await;
        let mut secrets = lucidos_engine::engine::engine_impl::stored_secret_values(engine.pool())
            .await
            .map_err(|_| "Could not prepare the choices query.")?;
        secrets.extend(lucidos_core::core::subprocess_secret_values(
            &env,
            lucidos_core::core::inherited_secret_env(),
        ));
        let mut input = serde_json::json!({
            "hook": hook.slug,
            "argument": name,
            "query": query,
            "limit": HOOK_CHOICE_LIMIT,
        });
        if let Some(context) = context {
            input["context"] = serde_json::to_value(context).map_err(|e| e.to_string())?;
        }
        crate::runner::run_choices(
            workspace,
            &staged.root().join(&hook.slug),
            script,
            definition.timeout_secs,
            input,
            &Confinement {
                sandbox: &sandbox,
                python: engine.python_runtime.as_ref(),
                env: &env,
            },
            &secrets,
        )
        .await
    }
}

fn choices_scope_failure(error: std::io::Error) -> String {
    match error
        .get_ref()
        .and_then(|e| e.downcast_ref::<ExactWriteScopeUnavailable>())
    {
        Some(reason) => format!(
            "Hook choices need a sandbox that confines file contents and metadata. {}",
            exact_write_scope_guidance(reason)
        ),
        None => error.to_string(),
    }
}

fn inspect_observing_hook(
    workspace: &Path,
    slug: &str,
    expected_hash: &str,
) -> Result<HookDefinition, Refusal> {
    let changed = |why: String| {
        Refusal::new(
            RefusalCause::Changed,
            format!("The hook '{slug}' {why} The owner arms it again or disarms it."),
            None,
        )
    };
    let root = crate::hooks_root(workspace).map_err(|why| {
        Refusal::new(
            RefusalCause::Changed,
            format!("The hook '{slug}' could not be asked: {why}"),
            None,
        )
    })?;
    match crate::load(&root, slug.to_string()) {
        HookListing::Valid {
            definition,
            content_hash,
            ..
        } if content_hash == expected_hash => Ok(definition),
        HookListing::Valid { .. } => Err(changed("changed since the owner armed it.".to_string())),
        HookListing::Invalid { problems, .. } => Err(changed(format!(
            "is no longer valid: {}",
            problems.join(" ")
        ))),
    }
}

fn checked_copy(
    workspace: &Path,
    armed: &ArmedHook,
) -> Result<(StagedHook, HookDefinition), Refusal> {
    let staged = StagedHook::stage(workspace, &armed.slug)?;
    let changed = |why: String| {
        Refusal::new(
            RefusalCause::Changed,
            format!(
                "The hook '{}' {why} The owner arms it again or disarms it.",
                armed.slug
            ),
            None,
        )
    };
    match crate::load(staged.root(), armed.slug.clone()) {
        HookListing::Valid {
            definition,
            content_hash,
            ..
        } if content_hash == armed.content_hash => Ok((staged, definition)),
        HookListing::Valid { .. } => Err(changed("changed since the owner armed it.".to_string())),
        HookListing::Invalid { problems, .. } => Err(changed(format!(
            "is no longer valid: {}",
            problems.join(" ")
        ))),
    }
}

fn condition_matches(definition: &HookDefinition, pending: &PendingEvent) -> bool {
    EventSubscription {
        event_type: definition.event_type.clone(),
        condition: definition.condition.clone(),
    }
    .matches(&pending.event_type, &pending.payload)
}

fn verdict_of(definition: &HookDefinition, answer: HookAnswer) -> HookVerdict {
    match answer {
        HookAnswer::Allow {
            events,
            knowhow,
            trace,
        } => HookVerdict::Allowed {
            events,
            knowhow,
            trace,
        },
        HookAnswer::NeedsInput { argument, choices } => match definition.arguments.get(&argument) {
            Some(declared) => HookVerdict::NeedsInput {
                argument,
                label: declared.label.clone(),
                create_label: declared.create_label.clone(),
                choices_timeout_secs: effective_timeout(definition.timeout_secs).as_secs(),
                choices: choices.unwrap_or_default(),
            },
            None => HookVerdict::Refused(Refusal::new(
                RefusalCause::InvalidAnswer,
                format!("The hook asked for the undeclared argument '{argument}'."),
                None,
            )),
        },
        HookAnswer::Refuse(refusal) => HookVerdict::Refused(refusal),
    }
}

#[cfg(test)]
#[path = "asker_tests.rs"]
mod tests;
