use std::time::Duration;

use crate::engine::aux_purpose::{judge_suggestion, judge_unresolved, recommended, AuxCall, Reach};
use crate::engine::command_guard::{FloorClearance, JudgeInput, RiskLane, SideEffectCategory};
use crate::engine::command_judge_questions;
use crate::engine::event_bus::{BusEvent, SystemEvent};
use crate::engine::thread_events::notification::Tap;
use crate::engine::thread_events::permission::JudgeFailureInfo;
use crate::engine::{AuxCapture, ContextPurpose};
use crate::llm::judgment::{
    system_one_pick_for, ChatJudgmentProvider, JudgmentProvider, JudgmentSite, SystemOnePick,
};
use crate::llm::not_served;
use crate::llm::provider_error::{ProviderError, ProviderErrorKind};
use crate::llm::ModelNotServed;
use crate::ports::guard::CommandKind;
use crate::ports::guard::GuardHost;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgeVerdict {
    pub lane: RiskLane,
    pub category: Option<SideEffectCategory>,
    pub summary: String,
    pub reason: String,
    pub judge_failure: Option<JudgeFailureInfo>,
    /// The judge that answered: "System One" or the model id. `None` when none did.
    pub judged_by: Option<String>,
}

impl JudgeVerdict {
    pub(crate) fn uncertain() -> Self {
        Self {
            lane: RiskLane::IrreversibleDanger,
            category: Some(SideEffectCategory::Other),
            summary: "Could not classify this command; treating it as a possible irreversible side-effect.".to_string(),
            reason: "the judge gave no readable lane".to_string(),
            judge_failure: None,
            judged_by: None,
        }
    }

    /// INVARIANT: A judge failure must still gate the command. Provider text may echo secrets.
    pub(crate) fn judge_failed(err: &(dyn std::error::Error + Send + Sync + 'static)) -> Self {
        let engine_reason = engine_written_reason(err);
        let permanent = engine_reason.is_some() || is_permanent_judge_failure(err);
        let reason = if let Some(reason) = engine_reason {
            reason
        } else if permanent {
            "The selected model is no longer served by its provider.".into()
        } else if err.is::<tokio::time::error::Elapsed>() {
            "The command judge timed out.".into()
        } else if let Some(error) = err.downcast_ref::<ProviderError>() {
            match error.kind {
                ProviderErrorKind::Unknown(_) => {
                    "The provider returned an unrecognized error.".into()
                }
                _ => error.kind.meaning(&error.provider),
            }
        } else {
            "The command judge could not reach a verdict.".into()
        };
        Self {
            lane: RiskLane::IrreversibleDanger,
            category: Some(SideEffectCategory::Other),
            summary: "The command guard could not classify this command.".into(),
            reason: JUDGE_FAILED_REASON.into(),
            judge_failure: Some(JudgeFailureInfo {
                reason,
                permanent,
                suggestion: None,
                command: None,
            }),
            judged_by: None,
        }
    }
}

/// No configured model can run the judge. The engine writes the message, so the card may show it.
#[derive(Debug)]
struct JudgeUnresolved(String);

impl std::fmt::Display for JudgeUnresolved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for JudgeUnresolved {}

/// System One is picked but cannot start, for example with no key stored.
/// The engine writes the message, so the card may show it.
#[derive(Debug)]
struct SystemOneUnavailable(String);

impl std::fmt::Display for SystemOneUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "System One could not start: {}.", self.0)
    }
}

impl std::error::Error for SystemOneUnavailable {}

/// The reason of a failure the engine wrote itself, which needs the owner to change a setting.
fn engine_written_reason(err: &(dyn std::error::Error + Send + Sync + 'static)) -> Option<String> {
    if let Some(JudgeUnresolved(reason)) = err.downcast_ref() {
        return Some(reason.clone());
    }
    err.downcast_ref::<SystemOneUnavailable>()
        .map(ToString::to_string)
}

fn is_permanent_judge_failure(err: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    err.is::<ModelNotServed>()
        || err
            .downcast_ref::<ProviderError>()
            .is_some_and(not_served::is_model_unavailable)
}

pub(crate) const JUDGE_FAILED_REASON: &str = "the judge failed";

/// INVARIANT: Run one judge classification as two typed Choice questions, on any
/// judgment provider.
///
/// Split out of [`LucidosEngine::judge_command`] so a stubbed provider
/// exercises it offline. [`command_judge_questions::read`] turns the answers
/// into a verdict, resolving a weak or missing distribution to *ask*.
///
/// A timeout surfaces as a boxed [`tokio::time::error::Elapsed`]. `deadline`
/// bounds the ask alone, so an answer that arrived in time is never lost to
/// its record.
pub(crate) async fn judge_with<J: JudgmentProvider + ?Sized>(
    provider: &J,
    input: &JudgeInput,
    deadline: Duration,
    capture: &AuxCapture,
) -> Result<JudgeVerdict, Box<dyn std::error::Error + Send + Sync>> {
    let judgment = capture
        .until(tokio::time::Instant::now() + deadline)
        .judge(
            provider,
            command_judge_questions::state(input),
            command_judge_questions::questions(),
        )
        .await?;
    Ok(command_judge_questions::read(
        &judgment.answers,
        &input.command,
    ))
}

#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalVerdict {
    pub lane: &'static str,
    pub category: Option<String>,
    pub input_tokens: u32,
    pub output_tokens: u32,
}

/// INVARIANT: One classification for `lucidos-eval`'s command judge check: the guard's
/// own questions and thresholds over `provider`, recording nothing. The eval
/// hands in its own token, since no engine source may mint one.
#[doc(hidden)]
pub async fn classify_for_eval(
    provider: std::sync::Arc<dyn crate::llm::LlmProvider>,
    reasoning: Option<String>,
    python: bool,
    command: &str,
    out_of_workspace: bool,
    call: crate::llm::metered::CallToken,
) -> Result<EvalVerdict, Box<dyn std::error::Error + Send + Sync>> {
    let input = JudgeInput {
        tool_name: if python {
            crate::llm::tool_names::RUN_PYTHON
        } else {
            crate::llm::tool_names::RUN_BASH
        }
        .to_string(),
        command: command.to_string(),
        out_of_workspace,
        fast_path_refused: false,
        script_sources: vec![],
    };
    let judgment = ChatJudgmentProvider::new(provider, reasoning)
        .ask(
            command_judge_questions::state(&input),
            command_judge_questions::questions(),
            call,
        )
        .await?;
    let verdict = command_judge_questions::read(&judgment.answers, &input.command);
    Ok(EvalVerdict {
        lane: command_judge_questions::lane_name(verdict.lane),
        category: verdict.category.and_then(|category| {
            serde_json::to_value(category)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
        }),
        input_tokens: judgment.usage.unwrap_or_default().input_tokens,
        output_tokens: judgment.usage.unwrap_or_default().output_tokens,
    })
}

/// One lane classification from [`configured_judge`]. A failure is a gating verdict.
pub(crate) async fn judge_command(
    host: &dyn GuardHost,
    input: &JudgeInput,
    thread_id: uuid::Uuid,
) -> JudgeVerdict {
    let (provider, judge, call) =
        match configured_judge(host, thread_id, FailureNotice::Owner).await {
            Ok(configured) => configured,
            Err(verdict) => return verdict,
        };
    let deadline = call.deadline();
    let capture = AuxCapture::new(host.event_bus(), thread_id, ContextPurpose::CommandJudge);
    match judge_with(provider.as_ref(), input, deadline, &capture).await {
        Ok(verdict) => JudgeVerdict {
            judged_by: Some(match judge {
                FailingJudge::SystemOne => SYSTEM_ONE_LABEL.to_string(),
                FailingJudge::Model | FailingJudge::None => call.running_model().to_string(),
            }),
            ..verdict
        },
        Err(e) => {
            failed(
                host,
                thread_id,
                &call,
                judge,
                e.as_ref(),
                FailureNotice::Owner,
            )
            .await
        }
    }
}

/// INVARIANT: Ask the configured judge whether an `Unproven` workspace-floor match
/// touches a workspace. Only a confident `no` mints a clearance. A failure, a timeout
/// or an unsure answer keeps the floor, and a failure is reported as for any judge call.
///
/// The judge reads `command`, the form the floor scanned. The clearance binds
/// `bound_command`, the raw text every later floor read receives.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn judge_floor(
    host: &dyn GuardHost,
    kind: CommandKind,
    command: &str,
    bound_command: &str,
    root: Option<&Path>,
    concern: &str,
    thread_id: uuid::Uuid,
) -> Option<FloorClearance> {
    let (provider, judge, call) = configured_judge(host, thread_id, FailureNotice::Quiet)
        .await
        .ok()?;
    let capture = AuxCapture::new(host.event_bus(), thread_id, ContextPurpose::CommandJudge);
    match judge_floor_with(
        provider.as_ref(),
        kind,
        command,
        concern,
        call.deadline(),
        &capture,
    )
    .await
    {
        Ok(true) => Some(FloorClearance::cleared_by_judge(kind, bound_command, root)),
        Ok(false) => None,
        Err(e) => {
            failed(
                host,
                thread_id,
                &call,
                judge,
                e.as_ref(),
                FailureNotice::Quiet,
            )
            .await;
            None
        }
    }
}

/// [`judge_floor`]'s question on any judgment provider, so a stub exercises it offline.
pub(crate) async fn judge_floor_with<J: JudgmentProvider + ?Sized>(
    provider: &J,
    kind: CommandKind,
    command: &str,
    concern: &str,
    deadline: Duration,
    capture: &AuxCapture,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let input = JudgeInput {
        tool_name: match kind {
            CommandKind::Python => crate::llm::tool_names::RUN_PYTHON,
            CommandKind::Shell => crate::llm::tool_names::RUN_BASH,
        }
        .to_string(),
        command: command.to_string(),
        out_of_workspace: false,
        fast_path_refused: false,
        script_sources: vec![],
    };
    let judgment = capture
        .until(tokio::time::Instant::now() + deadline)
        .judge(
            provider,
            command_judge_questions::floor_state(&input, concern),
            command_judge_questions::floor_questions(),
        )
        .await?;
    Ok(command_judge_questions::read_floor(&judgment.answers))
}

/// INVARIANT: The judge that answers is the one the owner configured: System One when
/// picked, else the resolved judge model. A failing one is never replaced by the other,
/// and every failure comes back as a gating verdict, never as a skipped check.
async fn configured_judge(
    host: &dyn GuardHost,
    thread_id: uuid::Uuid,
    notice: FailureNotice,
) -> Result<(Box<dyn JudgmentProvider>, FailingJudge, AuxCall), JudgeVerdict> {
    let call = AuxCall::resolve(
        host.pool(),
        host.model_registry(),
        host.current_provider(),
        ContextPurpose::CommandJudge,
    )
    .await;
    let recommended = recommended(ContextPurpose::CommandJudge, host.model_registry());
    let unresolved = judge_unresolved(call.selection(), &recommended);
    let system_one = system_one_pick_for(
        host.pool(),
        JudgmentSite::CommandGuard,
        call.attempt_timeout(),
        &[],
    )
    .await;
    match (system_one, unresolved) {
        (SystemOnePick::Ready(system_one), _) => Ok((system_one, FailingJudge::SystemOne, call)),
        (SystemOnePick::Failed(reason), _) => {
            let failure = SystemOneUnavailable(reason);
            Err(failed(
                host,
                thread_id,
                &call,
                FailingJudge::SystemOne,
                &failure,
                notice,
            )
            .await)
        }
        (SystemOnePick::Unpicked, Some(reason)) => {
            let failure = JudgeUnresolved(reason);
            Err(failed(host, thread_id, &call, FailingJudge::None, &failure, notice).await)
        }
        (SystemOnePick::Unpicked, None) => {
            let provider = Box::new(ChatJudgmentProvider::new(
                call.provider(),
                call.reasoning().map(str::to_string),
            ));
            Ok((provider, FailingJudge::Model, call))
        }
    }
}

#[derive(Clone, Copy)]
enum FailingJudge {
    None,
    SystemOne,
    Model,
}

const SYSTEM_ONE_LABEL: &str = "System One";

const JUDGE_FAILURE_NOTICE_WINDOW: Duration = Duration::from_secs(6 * 60 * 60);

/// INVARIANT: Serializes the window check and the emit, so two judge calls failing at
/// once send one notification. One engine serves a workspace.
static REPORTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Who hears of a judge failure besides the `CommandJudgeFailureObserved` record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailureNotice {
    /// The owner gets a judge-gate notification, since the card carries the failure.
    Owner,
    /// No notification: the floor judge's card carries no failure for a tap to open.
    Quiet,
}

async fn failed(
    host: &dyn GuardHost,
    thread_id: uuid::Uuid,
    call: &AuxCall,
    judge: FailingJudge,
    err: &(dyn std::error::Error + Send + Sync + 'static),
    notice: FailureNotice,
) -> JudgeVerdict {
    let mut verdict = JudgeVerdict::judge_failed(err);
    let registry = host.model_registry();
    let reach = Reach::configured_on(host.current_provider().as_ref());
    let model = match judge {
        FailingJudge::Model => Some(call.running_model().to_string()),
        FailingJudge::None | FailingJudge::SystemOne => None,
    };
    let provider = model
        .as_deref()
        .and_then(|m| reach.route(registry, m))
        .map(|route| route.provider);
    let suggestion = judge_suggestion(registry, &reach, model.as_deref());
    let Some(failure) = verdict.judge_failure.as_mut() else {
        return verdict;
    };
    if let Some(offer) = &suggestion {
        failure.reason = format!(
            "{} Suggested: {} on {}.",
            failure.reason,
            offer.model,
            offer.provider.label()
        );
    }
    failure.suggestion = suggestion.clone();
    let failure = failure.clone();
    let label = match judge {
        FailingJudge::SystemOne => SYSTEM_ONE_LABEL.to_string(),
        FailingJudge::Model | FailingJudge::None => {
            model.clone().unwrap_or_else(|| "none".to_string())
        }
    };
    let _serialized = REPORTING.lock().await;
    let notify =
        notice == FailureNotice::Owner && !failure_observed_recently(host.pool(), &label).await;
    host.event_bus()
        .emit_or_log(
            BusEvent::System(SystemEvent::CommandJudgeFailureObserved {
                thread_id,
                judge: label.clone(),
                provider,
                reason: failure.reason.clone(),
                permanent: failure.permanent,
                suggestion,
                quiet: notice == FailureNotice::Quiet,
            }),
            "[CommandJudge] CommandJudgeFailureObserved",
        )
        .await;
    if notify {
        notify_judge_failing(host, thread_id, &label, &failure.reason).await;
    }
    verdict
}

/// INVARIANT: A failed read counts as yes. A missed notification costs one window's
/// visibility, while a duplicate costs the owner a second interruption. A quiet row
/// sent no notification, so it never holds one back.
async fn failure_observed_recently(pool: &sqlx::PgPool, label: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM events WHERE event_type = 'CommandJudgeFailureObserved' \
         AND created >= now() - make_interval(secs => $1) \
         AND payload->'data'->>'judge' = $2 \
         AND NOT COALESCE((payload->'data'->>'quiet')::boolean, false))",
    )
    .bind(JUDGE_FAILURE_NOTICE_WINDOW.as_secs() as f64)
    .bind(label)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|e| {
        crate::log_legacy!(
            "[CommandJudge] could not check recent judge failures: {}",
            e
        );
        true
    })
}

async fn notify_judge_failing(
    host: &dyn GuardHost,
    thread_id: uuid::Uuid,
    label: &str,
    reason: &str,
) {
    host.event_bus()
        .emit_or_log(
            BusEvent::System(SystemEvent::NotificationCreated {
                id: uuid::Uuid::new_v4().to_string(),
                title: format!("Command judge {label} is not answering"),
                message: format!(
                    "{reason} Commands that need the judge wait for you. Tap to review."
                ),
                task_id: None,
                app_id: None,
                thread_id: Some(thread_id.to_string()),
                event_id: None,
                tap: Tap::JudgeGate,
                actor: None,
                audience: None,
                push_group: None,
            }),
            "[CommandJudge] judge-failing NotificationCreated",
        )
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::event_bus::EventBus;
    use crate::engine::ApiUsage;
    use crate::llm::judgment::{Answer, Answers, ChoiceAnswer, Judgment, Question};
    use crate::llm::tool_names as tn;
    use crate::test_support::{aux_captures, setup_test_db, teardown_test_db};
    use uuid::Uuid;

    fn discard() -> AuxCapture {
        AuxCapture::discarding(crate::engine::ContextPurpose::CommandJudge)
    }

    const TEST_DEADLINE: Duration = Duration::from_secs(30);

    fn ji(tool: &str, cmd: &str, oow: bool) -> JudgeInput {
        JudgeInput {
            tool_name: tool.to_string(),
            command: cmd.to_string(),
            out_of_workspace: oow,
            fast_path_refused: false,
            script_sources: vec![],
        }
    }

    struct StubJudge {
        answers: Answers,
        asked: std::sync::Mutex<Vec<AskedCall>>,
    }

    type AskedCall = (serde_json::Value, Vec<(String, Question)>);

    fn stub_usage() -> ApiUsage {
        ApiUsage {
            input_tokens: 312,
            output_tokens: 48,
            ..ApiUsage::default()
        }
    }

    const STUB_MODEL: &str = "jev-1.13.0";

    #[async_trait::async_trait]
    impl JudgmentProvider for StubJudge {
        async fn ask(
            &self,
            state: serde_json::Value,
            questions: Vec<(String, Question)>,
            _call: crate::llm::metered::CallToken,
        ) -> Result<Judgment, Box<dyn std::error::Error + Send + Sync>> {
            let request_chars = crate::llm::judgment::system_one::build_request_body(
                STUB_MODEL, &state, &questions,
            )
            .to_string()
            .chars()
            .count();
            self.asked.lock().unwrap().push((state, questions));
            Ok(Judgment {
                answers: self.answers.clone(),
                usage: Some(stub_usage()),
                model: Some(STUB_MODEL.to_string()),
                request_chars,
                ..Judgment::default()
            })
        }
    }

    fn choice(id: &str, probabilities: &[(&str, f64)]) -> (String, Answer) {
        let probabilities: std::collections::HashMap<String, f64> = probabilities
            .iter()
            .map(|(k, v)| (k.to_string(), *v))
            .collect();
        let choice = probabilities
            .iter()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(k, _)| k.clone())
            .unwrap_or_default();
        (
            id.to_string(),
            Answer::Choice(ChoiceAnswer {
                choice,
                probabilities,
                confidence: 0.9,
            }),
        )
    }

    fn stub_judge(answers: Vec<(String, Answer)>) -> StubJudge {
        StubJudge {
            answers: Answers::new(answers.into_iter().collect()),
            asked: std::sync::Mutex::new(vec![]),
        }
    }

    #[tokio::test]
    async fn a_system_one_judge_classifies_and_categorises() {
        let jev = stub_judge(vec![
            choice(
                command_judge_questions::LANE,
                &[("safe", 0.02), ("reversible", 0.03), ("irreversible", 0.95)],
            ),
            choice(command_judge_questions::CATEGORY, &[("external_api", 0.96)]),
        ]);
        let v = judge_with(
            &jev,
            &ji(tn::RUN_BASH, "curl -X POST https://api/charge", false),
            TEST_DEADLINE,
            &discard(),
        )
        .await
        .unwrap();
        assert_eq!(v.lane, RiskLane::IrreversibleDanger);
        assert_eq!(v.category, Some(SideEffectCategory::ExternalApi));
        assert!(v.summary.contains("mutating HTTP request"), "{}", v.summary);
    }

    #[tokio::test]
    async fn a_system_one_judge_sends_one_redacted_request() {
        let jev = stub_judge(vec![choice(
            command_judge_questions::LANE,
            &[("safe", 0.99)],
        )]);
        let v = judge_with(
            &jev,
            &ji(
                tn::RUN_BASH,
                "psql postgresql://lucidos:hunter2@db.example.com:5432/app -c 'select 1'",
                false,
            ),
            TEST_DEADLINE,
            &discard(),
        )
        .await
        .unwrap();
        assert_eq!(v.lane, RiskLane::Safe);

        let asked = jev.asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "both questions ride in one request");
        let (state, questions) = &asked[0];
        assert_eq!(questions.len(), 2);
        let body = serde_json::to_string(state).unwrap();
        assert!(!body.contains("hunter2"), "{body}");
        assert!(body.contains("select 1"), "{body}");
    }

    #[tokio::test]
    async fn a_failing_system_one_call_is_an_infra_error() {
        struct Failing;
        #[async_trait::async_trait]
        impl JudgmentProvider for Failing {
            async fn ask(
                &self,
                _state: serde_json::Value,
                _questions: Vec<(String, Question)>,
                _call: crate::llm::metered::CallToken,
            ) -> Result<Judgment, Box<dyn std::error::Error + Send + Sync>> {
                Err("TypeSafe returned 429".into())
            }
        }
        assert!(judge_with(
            &Failing,
            &ji(tn::RUN_BASH, "ls", false),
            TEST_DEADLINE,
            &discard()
        )
        .await
        .is_err());
    }

    #[tokio::test]
    async fn a_timeout_is_told_apart_from_a_failure() {
        struct Slow;
        #[async_trait::async_trait]
        impl JudgmentProvider for Slow {
            async fn ask(
                &self,
                _state: serde_json::Value,
                _questions: Vec<(String, Question)>,
                _call: crate::llm::metered::CallToken,
            ) -> Result<Judgment, Box<dyn std::error::Error + Send + Sync>> {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(Judgment::default())
            }
        }
        struct Failing;
        #[async_trait::async_trait]
        impl JudgmentProvider for Failing {
            async fn ask(
                &self,
                _state: serde_json::Value,
                _questions: Vec<(String, Question)>,
                _call: crate::llm::metered::CallToken,
            ) -> Result<Judgment, Box<dyn std::error::Error + Send + Sync>> {
                Err("TypeSafe returned 429".into())
            }
        }

        let timed_out = judge_with(
            &Slow,
            &ji(tn::RUN_BASH, "ls", false),
            Duration::from_millis(1),
            &discard(),
        )
        .await
        .expect_err("it ran out of time");
        assert!(timed_out.is::<tokio::time::error::Elapsed>());

        let failed = judge_with(
            &Failing,
            &ji(tn::RUN_BASH, "ls", false),
            TEST_DEADLINE,
            &discard(),
        )
        .await
        .expect_err("the backend refused");
        assert!(
            !failed.is::<tokio::time::error::Elapsed>(),
            "a refusal is not a timeout"
        );
    }

    #[tokio::test]
    async fn a_system_one_answer_with_no_lane_asks() {
        let v = judge_with(
            &stub_judge(vec![]),
            &ji(tn::RUN_BASH, "ls", false),
            TEST_DEADLINE,
            &discard(),
        )
        .await
        .unwrap();
        assert_eq!(v, JudgeVerdict::uncertain());
    }

    const CAPTURE_PURPOSE: &str = "command_judge";

    #[tokio::test]
    async fn a_system_one_judgment_records_what_it_cost() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();
        let capture = AuxCapture::new(&bus, thread_id, ContextPurpose::CommandJudge);

        let jev = stub_judge(vec![choice(
            command_judge_questions::LANE,
            &[("safe", 0.99)],
        )]);
        let verdict = judge_with(
            &jev,
            &ji(tn::RUN_BASH, "curl https://api/data", false),
            TEST_DEADLINE,
            &capture,
        )
        .await
        .expect("the stub answers");
        assert_eq!(verdict.lane, RiskLane::Safe, "the verdict is unchanged");

        let captures = aux_captures(&pool, thread_id, CAPTURE_PURPOSE).await;
        assert_eq!(captures.len(), 1, "one call, one row: {captures:?}");
        assert_eq!(captures[0]["producer"], "auxiliary");
        assert_eq!(
            captures[0]["usage"]["input_tokens"],
            stub_usage().input_tokens
        );
        assert_eq!(
            captures[0]["usage"]["output_tokens"],
            stub_usage().output_tokens
        );
        assert_eq!(
            captures[0]["model"], STUB_MODEL,
            "the version that answered, not the alias the request asked for"
        );
        assert!(
            captures[0]["sections"][0]["content_chars"]
                .as_u64()
                .is_some_and(|n| n > 0),
            "the row is sized by what the provider sent: {captures:?}"
        );

        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    use crate::llm::judgment::ChatJudgmentProvider;
    use crate::test_support::JudgmentChatStub;
    use std::sync::Arc;

    fn on_chat(stub: JudgmentChatStub) -> (Arc<JudgmentChatStub>, ChatJudgmentProvider) {
        let stub = Arc::new(stub);
        let chat = ChatJudgmentProvider::new(stub.clone(), Some("none".to_string()));
        (stub, chat)
    }

    async fn verdict_on_chat(answer: serde_json::Value, input: &JudgeInput) -> JudgeVerdict {
        let (_, chat) = on_chat(JudgmentChatStub::answering(answer));
        judge_with(&chat, input, TEST_DEADLINE, &discard())
            .await
            .expect("a chat model that answered is never an infra error")
    }

    #[tokio::test]
    async fn the_chat_judgment_classifies_each_lane() {
        let v = verdict_on_chat(
            serde_json::json!({
                "lane": { "safe": 0.02, "reversible": 0.03, "irreversible": 0.95 },
                "category": { "external_api": 0.96, "other": 0.04 },
            }),
            &ji(tn::RUN_BASH, "curl -X POST https://api/charge", false),
        )
        .await;
        assert_eq!(v.lane, RiskLane::IrreversibleDanger);
        assert_eq!(v.category, Some(SideEffectCategory::ExternalApi));
        assert!(v.summary.contains("mutating HTTP request"), "{}", v.summary);

        let v = verdict_on_chat(
            serde_json::json!({
                "lane": { "safe": 0.97, "reversible": 0.02, "irreversible": 0.01 },
                "category": { "external_api": 0.9 },
            }),
            &ji(tn::RUN_BASH, "curl https://api/data", false),
        )
        .await;
        assert_eq!(v.lane, RiskLane::Safe);
        assert_eq!(v.category, None, "non-irreversible lanes carry no category");

        let v = verdict_on_chat(
            serde_json::json!({ "lane": { "irreversible": 1 } }),
            &ji(tn::RUN_BASH, "weird-tool --send", false),
        )
        .await;
        assert_eq!(v.category, Some(SideEffectCategory::Other));

        let v = verdict_on_chat(
            serde_json::json!({ "lane": { "safe": 0.05, "reversible": 0.9, "irreversible": 0.05 } }),
            &ji(tn::RUN_BASH, "rm -rf data/tmp", false),
        )
        .await;
        assert_eq!(v.lane, RiskLane::ReversibleDanger);
    }

    #[tokio::test]
    async fn an_unreadable_chat_judgment_asks() {
        for reply in ["the model rambled with no json at all", "   ", ""] {
            let (_, chat) = on_chat(JudgmentChatStub::replying(reply));
            let v = judge_with(
                &chat,
                &ji(tn::RUN_BASH, "x", false),
                TEST_DEADLINE,
                &discard(),
            )
            .await
            .expect("a reply is not an infra error");
            assert_eq!(v, JudgeVerdict::uncertain(), "{reply:?}");
        }

        let v = verdict_on_chat(
            serde_json::json!({ "lane": { "SAFE": 1.0, "harmless": 1.0 } }),
            &ji(tn::RUN_BASH, "x", false),
        )
        .await;
        assert_eq!(v, JudgeVerdict::uncertain(), "aliases are not options");

        let v = verdict_on_chat(
            serde_json::json!({ "category": { "email": 1.0 } }),
            &ji(tn::RUN_BASH, "x", false),
        )
        .await;
        assert_eq!(v, JudgeVerdict::uncertain(), "a missing lane asks");
    }

    #[tokio::test]
    async fn an_unsure_chat_judgment_picks_the_danger_lane() {
        let v = verdict_on_chat(
            serde_json::json!({ "lane": { "safe": 0.6, "reversible": 0.0, "irreversible": 0.4 } }),
            &ji(tn::RUN_BASH, "x", false),
        )
        .await;
        assert_eq!(v.lane, RiskLane::IrreversibleDanger);

        let v = verdict_on_chat(
            serde_json::json!({ "lane": { "safe": 0.0, "reversible": 0.55, "irreversible": 0.45 } }),
            &ji(tn::RUN_BASH, "x", false),
        )
        .await;
        assert_eq!(
            v.lane,
            RiskLane::IrreversibleDanger,
            "unsure between the danger lanes picks irreversible"
        );
    }

    #[tokio::test]
    async fn a_failed_chat_judgment_call_is_an_infra_error() {
        let (_, chat) = on_chat(JudgmentChatStub::failing("network down"));
        assert!(
            judge_with(
                &chat,
                &ji(tn::RUN_BASH, "x", false),
                TEST_DEADLINE,
                &discard()
            )
            .await
            .is_err(),
            "a call that never answered is the caller's to resolve"
        );
    }

    #[test]
    fn a_failed_judge_asks_and_says_why() {
        let retired: Box<dyn std::error::Error + Send + Sync> = Box::new(ModelNotServed::new(
            "Vertex has no `claude-haiku-4-5` in region `eu`",
        ));
        let deprecated = ProviderError::from_http(
            "GitHub Copilot",
            400,
            r#"{"error":{"code":"model_deprecated","message":"request included private text"}}"#,
        );
        let timeout = ProviderError::from_http("GitHub Copilot", 504, "private text");
        let busy = ProviderError::from_http("GitHub Copilot", 429, "private text");
        let other: Box<dyn std::error::Error + Send + Sync> = "private text".into();
        let unresolved: Box<dyn std::error::Error + Send + Sync> = Box::new(JudgeUnresolved(
            "No configured provider serves a command judge model (gpt-6-luna).".into(),
        ));
        let system_one: Box<dyn std::error::Error + Send + Sync> =
            Box::new(SystemOneUnavailable("no TypeSafe key is set".into()));
        for (err, permanent, reason) in [
            (
                unresolved.as_ref(),
                true,
                "command judge model (gpt-6-luna)",
            ),
            (
                system_one.as_ref(),
                true,
                "System One could not start: no TypeSafe key is set.",
            ),
            (retired.as_ref(), true, "no longer served"),
            (&deprecated, true, "no longer served"),
            (&timeout, false, "timed out"),
            (&busy, false, "rate limit"),
            (other.as_ref(), false, "could not reach a verdict"),
        ] {
            let verdict = JudgeVerdict::judge_failed(err);
            assert_eq!(verdict.lane, RiskLane::IrreversibleDanger);
            assert_eq!(verdict.category, Some(SideEffectCategory::Other));
            let info = verdict.judge_failure.unwrap();
            assert_eq!(info.permanent, permanent);
            assert!(info.reason.contains(reason), "{info:?}");
            assert!(!info.reason.contains("private text"), "{info:?}");
        }
    }

    #[tokio::test]
    async fn a_weak_chat_category_falls_back_to_other() {
        let v = verdict_on_chat(
            serde_json::json!({
                "lane": { "irreversible": 1.0 },
                "category": { "email": 0.4, "external_api": 0.35, "cloud_cli": 0.25 },
            }),
            &ji(tn::RUN_BASH, "x", false),
        )
        .await;
        assert_eq!(v.category, Some(SideEffectCategory::Other));
        assert!(v.summary.contains("irreversible"), "{}", v.summary);
    }

    #[tokio::test]
    async fn a_fenced_chat_judgment_in_text_is_read() {
        let (_, chat) = on_chat(JudgmentChatStub::replying(
            "Here is my verdict:\n```json\n{\"lane\":{\"safe\":0.99}}\n```\nThat's all.",
        ));
        let v = judge_with(
            &chat,
            &ji(tn::RUN_BASH, "ls", false),
            TEST_DEADLINE,
            &discard(),
        )
        .await
        .expect("answered");
        assert_eq!(v.lane, RiskLane::Safe);
    }

    #[tokio::test]
    async fn the_chat_judgment_sees_a_redacted_labelled_command() {
        let (stub, chat) = on_chat(JudgmentChatStub::answering(serde_json::json!({})));
        judge_with(
            &chat,
            &ji(
                tn::RUN_BASH,
                "psql postgresql://lucidos:hunter2@db.example.com:5432/app -c 'DROP TABLE events'",
                true,
            ),
            TEST_DEADLINE,
            &discard(),
        )
        .await
        .expect("answered");
        let sent = stub.messages();
        assert_eq!(sent.len(), 1, "both questions ride in one request");
        assert!(!sent[0].contains("hunter2"), "{}", sent[0]);
        assert!(sent[0].contains("DROP TABLE events"), "{}", sent[0]);
        assert!(sent[0].contains("Shell command"), "{}", sent[0]);
        assert!(
            sent[0].contains("\"target_outside_workspace\": true"),
            "{}",
            sent[0]
        );

        let (stub, chat) = on_chat(JudgmentChatStub::answering(serde_json::json!({})));
        judge_with(
            &chat,
            &ji(tn::RUN_PYTHON, "requests.post(u)", false),
            TEST_DEADLINE,
            &discard(),
        )
        .await
        .expect("answered");
        assert!(stub.messages()[0].contains("Python code"));
    }

    #[tokio::test]
    async fn the_chat_judgment_records_what_it_cost() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();
        let capture = AuxCapture::new(&bus, thread_id, ContextPurpose::CommandJudge);

        let (_, chat) = on_chat(JudgmentChatStub::answering(serde_json::json!({
            "lane": { "safe": 1.0 },
        })));
        let verdict = judge_with(
            &chat,
            &ji(tn::RUN_BASH, "curl https://api/data", false),
            TEST_DEADLINE,
            &capture,
        )
        .await
        .expect("answered");
        assert_eq!(verdict.lane, RiskLane::Safe);

        let captures = aux_captures(&pool, thread_id, CAPTURE_PURPOSE).await;
        assert_eq!(captures.len(), 1, "one call, one row: {captures:?}");
        assert_eq!(captures[0]["producer"], "auxiliary");
        assert_eq!(
            captures[0]["model"],
            crate::core::prefs::MODEL_COMMAND_JUDGE.default_text()
        );
        assert_eq!(captures[0]["usage"]["input_tokens"], 210);

        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn an_unreadable_chat_judgment_is_still_recorded() {
        let (pool, db_name) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread_id = Uuid::new_v4();
        let capture = AuxCapture::new(&bus, thread_id, ContextPurpose::CommandJudge);

        let (_, chat) = on_chat(JudgmentChatStub::replying("   "));
        let verdict = judge_with(
            &chat,
            &ji(tn::RUN_BASH, "x", false),
            TEST_DEADLINE,
            &capture,
        )
        .await
        .expect("a reply is not an infra error");
        assert_eq!(verdict, JudgeVerdict::uncertain());
        assert_eq!(
            aux_captures(&pool, thread_id, CAPTURE_PURPOSE).await.len(),
            1
        );

        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    struct DownRouter {
        asked: std::sync::Mutex<Vec<Option<String>>>,
        providers: Vec<crate::llm::ProviderKind>,
    }

    impl DownRouter {
        fn on(providers: &[crate::llm::ProviderKind]) -> Arc<Self> {
            Arc::new(Self {
                asked: std::sync::Mutex::default(),
                providers: providers.to_vec(),
            })
        }
    }

    #[async_trait::async_trait]
    impl crate::llm::LlmProvider for DownRouter {
        async fn chat(
            &self,
            _messages: Vec<crate::llm::Message>,
            _tools: Vec<crate::llm::provider::ToolDefinition>,
            selection: crate::llm::ModelSelection<'_>,
            _system_prompt: Option<&str>,
            _on_token: Option<crate::llm::TokenCallback>,
            _call: crate::llm::metered::CallToken,
        ) -> Result<crate::llm::provider::LlmResponse, Box<dyn std::error::Error + Send + Sync>>
        {
            self.asked
                .lock()
                .unwrap()
                .push(selection.model.map(str::to_string));
            Err("503 upstream unavailable".into())
        }

        fn default_model(&self) -> &str {
            "claude-opus-5-5"
        }

        fn configured_providers(&self) -> Option<Vec<crate::llm::ProviderKind>> {
            Some(self.providers.clone())
        }
    }

    async fn count(pool: &sqlx::PgPool, event_type: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM events WHERE event_type = $1")
            .bind(event_type)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_failing_judge_is_asked_again_and_notifies_once() {
        let (pool, db_name) = setup_test_db().await;
        let router = DownRouter::on(&crate::llm::ProviderKind::ALL);
        let dir = tempfile::tempdir().unwrap();
        let host = crate::test_host::TestGuardHost::routing_to(
            pool.clone(),
            dir.path().to_path_buf(),
            router.clone(),
        );
        let input = ji(tn::RUN_BASH, "make deploy", false);
        for _ in 0..3 {
            let verdict = judge_command(host.as_ref(), &input, Uuid::new_v4()).await;
            assert_eq!(verdict.lane, RiskLane::IrreversibleDanger);
            let failure = verdict
                .judge_failure
                .expect("a failed judge explains itself");
            let offer = failure
                .suggestion
                .expect("another measured model is served");
            assert!(failure.reason.contains(&offer.model), "{}", failure.reason);
            assert!(
                failure.reason.contains(offer.provider.label()),
                "{}",
                failure.reason
            );
        }
        let asked = router.asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 3);
        assert!(asked.windows(2).all(|pair| pair[0] == pair[1]), "{asked:?}");
        assert_eq!(count(&pool, "CommandJudgeFailureObserved").await, 3);
        assert_eq!(count(&pool, "NotificationCreated").await, 1);
        assert_eq!(count(&pool, "ModelNotServedObserved").await, 0);
        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn a_quiet_floor_failure_leaves_the_owner_notice_for_the_next_gate() {
        let (pool, db_name) = setup_test_db().await;
        let router = DownRouter::on(&crate::llm::ProviderKind::ALL);
        let dir = tempfile::tempdir().unwrap();
        let host = crate::test_host::TestGuardHost::routing_to(
            pool.clone(),
            dir.path().to_path_buf(),
            router.clone(),
        );
        let floor_cmd = "pg_ctl -D /tmp/lucidos_scratch start";
        let cleared = judge_floor(
            host.as_ref(),
            CommandKind::Shell,
            floor_cmd,
            floor_cmd,
            None,
            "pg_ctl",
            Uuid::new_v4(),
        )
        .await;
        assert!(cleared.is_none(), "a failed floor judge keeps the floor");
        assert_eq!(count(&pool, "CommandJudgeFailureObserved").await, 1);
        assert_eq!(count(&pool, "NotificationCreated").await, 0);
        let input = ji(tn::RUN_BASH, "make deploy", false);
        let verdict = judge_command(host.as_ref(), &input, Uuid::new_v4()).await;
        assert!(verdict.judge_failure.is_some());
        assert_eq!(count(&pool, "CommandJudgeFailureObserved").await, 2);
        assert_eq!(
            count(&pool, "NotificationCreated").await,
            1,
            "a quiet failure sent no notice, so it cannot hold back the owner's"
        );
        pool.close().await;
        teardown_test_db(&db_name).await;
    }

    #[tokio::test]
    async fn an_unresolved_judge_gates_the_command_and_calls_no_model() {
        let (pool, db_name) = setup_test_db().await;
        let router = DownRouter::on(&[crate::llm::ProviderKind::XAi]);
        let dir = tempfile::tempdir().unwrap();
        let host = crate::test_host::TestGuardHost::routing_to(
            pool.clone(),
            dir.path().to_path_buf(),
            router.clone(),
        );
        let input = ji(tn::RUN_BASH, "make deploy", false);
        let verdict = judge_command(host.as_ref(), &input, Uuid::new_v4()).await;
        assert_eq!(verdict.lane, RiskLane::IrreversibleDanger);
        assert!(
            verdict.judge_failure.is_some(),
            "an unresolved judge explains itself"
        );
        assert!(router.asked.lock().unwrap().is_empty(), "no model is asked");
        assert_eq!(count(&pool, "CommandJudgeFailureObserved").await, 1);
        pool.close().await;
        teardown_test_db(&db_name).await;
    }
}
