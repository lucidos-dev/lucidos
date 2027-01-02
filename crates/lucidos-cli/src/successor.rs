//! `lucidos successor`: run a *handoff checkpoint*, and continue this thread
//! in a *successor session*: a fresh session in the same thread, which carries
//! on with a clean context.

use crate::http::{client as http_client, format_request_error, ConnectRetry};
use crate::workspace::{BoxError, Workspace};

/// `lucidos successor --help`: the whole procedure, so the engine prompt can
/// stay one line.
pub(crate) const HELP: &str = "\
Continue this thread in a successor session: a fresh session in this same thread, which carries \
on with a clean context.

When: the user says \"handoff this session\", or picks an `Implement in a fresh session` option \
on a card. In a Lucidos thread, advice to run `/clear` or to write a handoff file means this.

At a handoff checkpoint, run `lucidos successor offer --at <name>` as your flow writes it, and \
follow what it prints. A repository names its checkpoints in its plan skill, review flow or \
agent instructions; the `coding-agent-flows` system knowhow shows how to wire one. \
`--progress <done>/<total>` says how many units of the flow's work are done, and the engine's \
handoff estimate reads the units left. Without `--ask` the checkpoint is automatic: the \
output says to hand off, and on which implementer, or to carry on. `--default-floor` \
declares the default rung the floor for an automatic run: a thread below it hands off onto \
it, and the output names a risk rung for security work or a costly one-way door. With \
`--ask` it is offered: the output says which question card to put to the user.

How:
1. Write the handoff narrative to `.lucidos/handoff.md` in the current worktree. It needs \
one markdown heading for each of: Outcomes, Decisions, Gotchas, State, Next step, Files. \
Write it for a reader with none of this session's context. Cover what was learned, what was \
settled and why, what bit you, and where things stand. Then name the first step and the files \
that matter.
2. Run `lucidos successor start --narrative .lucidos/handoff.md`. At an automatic checkpoint, add the `--at` \
and `--progress` flags `offer` printed.
3. End your turn. The successor session starts in this thread once it ends, and reads your \
narrative first.

The successor session runs on this thread's implementer: its backend, model and reasoning \
effort. `--coding-agent`, `--coding-agent-model` and `--reasoning-effort` name another, as on \
`spawn-thread`. A model carries over only on the same backend. Naming this thread's model \
without a `[1m]` suffix keeps its exact id, `[1m]` included, so the session reads the same \
prompt cache. An effort carries over only on the same backend while the new model accepts it. \
Lucidos refuses a model or effort the backend does not offer, and lists the ones it does. A \
model or effort you name must be a rung on the intelligence ladder (`lucidos \
intelligence-ladder`). Carrying this thread's own over is never refused.

The thread keeps its branch, its worktree and its change, uncommitted work included. A parent \
waiting on this thread keeps waiting, and hears from it once at the real end. A handoff needs \
no approval.";

/// The calling thread, which is the only thread a handoff can start from.
fn own_thread_id() -> Result<String, BoxError> {
    std::env::var("LUCIDOS_THREAD_ID").map_err(|_| {
        "LUCIDOS_THREAD_ID is not set: run this inside the coding-agent thread that continues"
            .into()
    })
}

/// The *implementer* a handoff names for its successor session. An unset
/// field carries over from this thread, as the engine decides.
#[derive(Debug, Default)]
pub(crate) struct ImplementerChoice {
    pub(crate) coding_agent: Option<crate::CliCodingAgent>,
    pub(crate) model: Option<String>,
    pub(crate) reasoning_effort: Option<String>,
}

/// A *handoff checkpoint* run, as `--at` and `--progress` name it. The engine
/// validates both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CheckpointRun {
    pub(crate) name: String,
    pub(crate) progress: Option<String>,
}

impl CheckpointRun {
    /// The flags that name this run again on `successor start`.
    fn flags(&self) -> String {
        match &self.progress {
            Some(progress) => format!("--at {} --progress {progress}", self.name),
            None => format!("--at {}", self.name),
        }
    }

    /// The `checkpoint` and `progress` fields of the start body.
    fn start_fields(&self) -> Vec<(&'static str, String)> {
        let mut fields = vec![("checkpoint", self.name.clone())];
        if let Some(progress) = &self.progress {
            fields.push(("progress", progress.clone()));
        }
        fields
    }
}

/// How a checkpoint run decides: alone, or by offering the user a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CheckpointKind {
    /// With `default_floor`, the engine may offer the floor and risk rungs.
    Automatic {
        default_floor: bool,
    },
    Offered,
}

/// A rung on the intelligence ladder, exactly as the engine named it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OfferedIntelligenceRung {
    pub(crate) model: String,
    pub(crate) effort: String,
}

impl OfferedIntelligenceRung {
    fn describe(&self) -> String {
        format!("model {} at {} effort", self.model, self.effort)
    }

    /// The `successor start` flags that start a successor session on this rung.
    fn flags(&self) -> String {
        format!(
            "--coding-agent-model {} --reasoning-effort {}",
            self.model, self.effort
        )
    }
}

fn parse_offered_intelligence_rung(
    value: Option<&serde_json::Value>,
) -> Option<OfferedIntelligenceRung> {
    let text = |key: &str| Some(value?.get(key)?.as_str()?.to_string());
    Some(OfferedIntelligenceRung {
        model: text("model")?,
        effort: text("effort")?,
    })
}

/// Which implementer a suggested handoff runs on.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum HandoffOn {
    /// The handoff pays, and no floor rung is offered.
    ThisImplementer {
        saving_usd: Option<f64>,
        cost_usd: Option<f64>,
    },
    /// The run declared the default floor, and this thread sits below it.
    FloorRung(OfferedIntelligenceRung),
}

/// The engine's verdict at an automatic checkpoint, as the CLI reads it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AutomaticVerdict {
    HandOff {
        on: HandoffOn,
        risk_rung: Option<OfferedIntelligenceRung>,
        ceiling: Option<CeilingReason>,
    },
    /// Only the risk rung is offered: carry on unless the change passes one
    /// of its two tests. `stay` is why carrying on is right, when known.
    RiskRungOnly {
        risk_rung: OfferedIntelligenceRung,
        stay: Option<StayReason>,
    },
    /// `None` when the engine named no reason this CLI knows.
    DoesNotPay(Option<StayReason>),
    /// The engine answered, but its verdict holds no reading.
    Unknown,
}

/// Why the engine says staying is right here, with the numbers it sent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum StayReason {
    SmallContext {
        context_tokens: u64,
        floor_tokens: u64,
    },
    CostsMore {
        saving_usd: f64,
        cost_usd: f64,
    },
    OpenChange,
    AlreadyHandedOff,
}

impl StayReason {
    fn parse(body: &serde_json::Value) -> Option<Self> {
        let handoff = &body["handoff"];
        let estimate = &handoff["estimate"];
        match handoff.get("stay_reason")?.as_str()? {
            "small-context" => Some(Self::SmallContext {
                context_tokens: body["input_tokens"].as_u64()?,
                floor_tokens: estimate["floor_tokens"].as_u64()?,
            }),
            "costs-more" => Some(Self::CostsMore {
                saving_usd: estimate["saving_usd"].as_f64()?,
                cost_usd: estimate["cost_usd"].as_f64()?,
            }),
            "open-change" => Some(Self::OpenChange),
            "already-handed-off" => Some(Self::AlreadyHandedOff),
            _ => None,
        }
    }

    pub(crate) fn describe(reason: Option<Self>) -> String {
        match reason {
            None => "the handoff estimate says a fresh session does not pay here".into(),
            Some(Self::SmallContext {
                context_tokens,
                floor_tokens,
            }) => format!(
                "this session holds {}k tokens, and Lucidos never recommends a fresh session at \
                 or under {}k",
                context_tokens / 1000,
                floor_tokens / 1000
            ),
            Some(Self::CostsMore {
                saving_usd,
                cost_usd,
            }) => format!(
                "a fresh session saves about ${saving_usd:.2} here and costs about \
                 ${cost_usd:.2}"
            ),
            Some(Self::OpenChange) => {
                "this thread holds an open change, and a fresh session would start new work on \
                 its branch"
                    .into()
            }
            Some(Self::AlreadyHandedOff) => "this thread has already handed off".into(),
        }
    }
}

/// Why the *context ceiling* alone makes a handoff due here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CeilingReason {
    /// The session is past it, whatever the estimate says.
    Past,
    /// The work left would cross it, and a fresh session has more room.
    Ahead,
}

impl CeilingReason {
    /// An engine that sends no flag reads as no reason. An older one sends
    /// `reaches_ceiling` alone.
    fn parse(handoff: &serde_json::Value) -> Option<Self> {
        let set = |flag: Option<&serde_json::Value>| flag.and_then(|v| v.as_bool()) == Some(true);
        if set(handoff.get("past_ceiling")) {
            Some(Self::Past)
        } else if set(handoff.get("pays"))
            && ["near_ceiling", "reaches_ceiling"]
                .iter()
                .any(|flag| set(handoff["estimate"].get(flag)))
        {
            Some(Self::Ahead)
        } else {
            None
        }
    }

    pub(crate) fn describe(self) -> &'static str {
        match self {
            Self::Past => "This session is past its context ceiling",
            Self::Ahead => {
                "The work left would take this session past its context ceiling, and a fresh \
                 session has more room below it"
            }
        }
    }

    /// What an automatic checkpoint tells the agent first.
    fn lead(self) -> String {
        let so = match self {
            Self::Past => "hand off here whatever the handoff estimate says",
            Self::Ahead => "hand off here",
        };
        format!("{}, so {so}.", self.describe())
    }
}

/// The *context ceiling* in force, as the engine names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
enum CeilingInForce {
    Off,
    /// A share of a context window the session never reported.
    Unknown,
    Tokens(u64),
}

/// What the handoff estimate read. A field the engine did not send is `None`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct EstimateInputs {
    context_tokens: Option<u64>,
    calls_left: Option<f64>,
    fresh_tokens: Option<f64>,
    ceiling: Option<CeilingInForce>,
}

impl EstimateInputs {
    pub(crate) fn parse(body: &serde_json::Value) -> Self {
        let estimate = &body["handoff"]["estimate"];
        Self {
            context_tokens: body["input_tokens"].as_u64(),
            calls_left: estimate["calls_left"].as_f64(),
            fresh_tokens: estimate["fresh_tokens"].as_f64(),
            ceiling: serde::Deserialize::deserialize(&estimate["ceiling"]).ok(),
        }
    }

    /// One short sentence per input that came, each with a leading space.
    pub(crate) fn describe(&self) -> String {
        let calls = self.calls_left.map(|calls| match calls.round() {
            1.0 => " About 1 call left.".to_string(),
            calls => format!(" About {calls} calls left."),
        });
        let fresh = self.fresh_tokens.map(|fresh| {
            format!(
                " A fresh session starts near {}k tokens.",
                fresh as u64 / 1000
            )
        });
        let session = self.context_tokens.map(|context| {
            let holds = format!(" This session holds {}k", context / 1000);
            match self.ceiling {
                None => format!("{holds} tokens."),
                Some(CeilingInForce::Off) => {
                    format!("{holds}, and no context ceiling applies.")
                }
                Some(CeilingInForce::Unknown) => {
                    format!("{holds}, and its context window is unknown, so its ceiling is too.")
                }
                Some(CeilingInForce::Tokens(ceiling)) => {
                    let of = if context > ceiling { ", past" } else { " of" };
                    format!("{holds}{of} its {}k context ceiling.", ceiling / 1000)
                }
            }
        });
        [calls, fresh, session].into_iter().flatten().collect()
    }
}

pub(crate) fn parse_verdict(body: &serde_json::Value) -> AutomaticVerdict {
    let handoff = &body["handoff"];
    let pays = handoff.get("pays").and_then(|v| v.as_bool());
    let floor_rung = parse_offered_intelligence_rung(handoff.get("floor_rung"));
    let risk_rung = parse_offered_intelligence_rung(handoff.get("risk_rung"));
    let ceiling = CeilingReason::parse(handoff);
    if ceiling.is_none() && pays != Some(true) && floor_rung.is_none() && risk_rung.is_none() {
        return match pays {
            Some(false) => AutomaticVerdict::DoesNotPay(StayReason::parse(body)),
            _ => AutomaticVerdict::Unknown,
        };
    }
    let usd = |key: &str| handoff["estimate"].get(key).and_then(|v| v.as_f64());
    let on = match (floor_rung, pays) {
        (Some(floor), _) => HandoffOn::FloorRung(floor),
        (None, _) if ceiling.is_some() => HandoffOn::ThisImplementer {
            saving_usd: None,
            cost_usd: None,
        },
        (None, Some(true)) => HandoffOn::ThisImplementer {
            saving_usd: usd("saving_usd"),
            cost_usd: usd("cost_usd"),
        },
        (None, _) => {
            return risk_rung.map_or(AutomaticVerdict::Unknown, |risk_rung| {
                AutomaticVerdict::RiskRungOnly {
                    risk_rung,
                    stay: StayReason::parse(body),
                }
            })
        }
    };
    AutomaticVerdict::HandOff {
        on,
        risk_rung,
        ceiling,
    }
}

/// The two tests that send a handoff to the risk rung.
const RISK_TESTS: &str = "security work (a security or authority boundary, secrets, \
     credentials, pairing, sandboxing, or what an agent may do) or a costly one-way door (a \
     migration or new stored format, a published contract, a release or install format, or \
     destroyed data or git work)";

/// Handing off needs no approval, so the user has nothing to decide.
const HAND_OFF_NOW: &str = "Hand off now and ask nothing: the user has no choice to make.";

/// What an automatic checkpoint prints. It names an implementer only for a
/// rung the engine offered, and asks nothing.
pub(crate) fn automatic_text(
    verdict: &AutomaticVerdict,
    inputs: &EstimateInputs,
    run: &CheckpointRun,
) -> String {
    const CARRY_ON: &str = "Carry on in this session and ask nothing:";
    let inputs = inputs.describe();
    match verdict {
        AutomaticVerdict::DoesNotPay(reason) => {
            format!("{CARRY_ON} {}.{inputs}", StayReason::describe(*reason))
        }
        AutomaticVerdict::Unknown => {
            format!("{CARRY_ON} Lucidos could not estimate a handoff here.")
        }
        AutomaticVerdict::HandOff {
            on,
            risk_rung,
            ceiling,
        } => {
            let ceiling_lead = ceiling.map(CeilingReason::lead);
            let (lead, floor) = match (on, ceiling_lead) {
                (HandoffOn::ThisImplementer { .. }, Some(lead)) => (lead, None),
                (
                    HandoffOn::ThisImplementer {
                        saving_usd,
                        cost_usd,
                    },
                    None,
                ) => {
                    let figures = match (saving_usd, cost_usd) {
                        (Some(saving), Some(cost)) => {
                            format!(" It saves about ${saving:.2} and costs about ${cost:.2}.")
                        }
                        _ => String::new(),
                    };
                    (
                        format!("The handoff estimate says a fresh session pays here.{figures}"),
                        None,
                    )
                }
                (HandoffOn::FloorRung(floor), lead) => (
                    format!(
                        "{}This checkpoint runs on the default floor, and this thread runs \
                         below it: hand off on the floor rung, {}.",
                        lead.map_or(String::new(), |lead| format!("{lead} ")),
                        floor.describe()
                    ),
                    Some(floor),
                ),
            };
            let risk = risk_rung.as_ref().map_or(String::new(), |risk| {
                format!(
                    " If the change is {RISK_TESTS}, hand off on the risk rung instead, {}, \
                     and say why in one line.",
                    risk.describe()
                )
            });
            let steps = handoff_steps(run, floor, risk_rung.as_ref());
            format!("{lead}{inputs}{risk} {HAND_OFF_NOW} {steps}")
        }
        AutomaticVerdict::RiskRungOnly { risk_rung, stay } => {
            let steps = handoff_steps(run, Some(risk_rung), None);
            let why = stay.map_or(String::new(), |reason| {
                format!(" ({})", StayReason::describe(Some(reason)))
            });
            format!(
                "Carry on in this session and ask nothing{why}, unless the change is \
                 {RISK_TESTS}. Then hand off on the risk rung, {}, and say why in one line. \
                 {HAND_OFF_NOW} {steps}{inputs}",
                risk_rung.describe()
            )
        }
    }
}

/// The numbered steps of an automatic handoff: on `rung`, else on this
/// thread's implementer. `risk_rung` names the alternative flags.
fn handoff_steps(
    run: &CheckpointRun,
    rung: Option<&OfferedIntelligenceRung>,
    risk_rung: Option<&OfferedIntelligenceRung>,
) -> String {
    let start = match rung {
        None => format!(
            "`lucidos successor start --narrative .lucidos/handoff.md {}`, with no other flags, so the \
             successor session runs on this thread's implementer.",
            run.flags()
        ),
        Some(rung) => format!(
            "`lucidos successor start --narrative .lucidos/handoff.md {} {}`.",
            run.flags(),
            rung.flags()
        ),
    };
    let risk = risk_rung.map_or(String::new(), |risk| {
        format!(" On the risk rung, name `{}` instead.", risk.flags())
    });
    format!(
        "1. Write the handoff narrative to `.lucidos/handoff.md` in the current worktree. \
         Use the six sections \
         `lucidos successor --help` names. Its next step is the step of your flow that follows \
         this checkpoint. Quote your flow's remaining checkpoint instructions in it, so the \
         successor session keeps running them. 2. Run {start}{risk} 3. End your turn: the \
         successor session starts in this thread once it ends."
    )
}

/// The body of `POST /api/v1/threads/:id/handoff-checkpoints`.
pub(crate) fn checkpoint_body(run: &CheckpointRun, kind: CheckpointKind) -> serde_json::Value {
    let mut body = serde_json::json!({ "name": run.name });
    if let Some(progress) = &run.progress {
        body["progress"] = progress.clone().into();
    }
    match kind {
        CheckpointKind::Offered => body["offered"] = true.into(),
        CheckpointKind::Automatic {
            default_floor: true,
        } => body["default_floor"] = true.into(),
        CheckpointKind::Automatic {
            default_floor: false,
        } => {}
    }
    body
}

/// Other backends are alternatives to an actionable own-backend handoff.
fn other_backend_text(body: &serde_json::Value, verdict: &AutomaticVerdict) -> String {
    if body["can_hand_off"] != true
        || !matches!(
            verdict,
            AutomaticVerdict::HandOff { .. } | AutomaticVerdict::RiskRungOnly { .. }
        )
    {
        return String::new();
    }
    let mut out = String::new();
    for entry in body["handoff"]["other_backends"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(backend) = entry["coding_agent"]
            .as_str()
            .and_then(|id| <crate::CliCodingAgent as clap::ValueEnum>::from_str(id, false).ok())
            .map(crate::CliCodingAgent::as_wire)
        else {
            continue;
        };
        let Some(floor) = parse_offered_intelligence_rung(entry.get("floor_rung")) else {
            continue;
        };
        out.push_str(&format!(
            "\nOther backend {backend}: floor `--coding-agent {backend} {}`.",
            floor.flags()
        ));
        if let Some(risk) = parse_offered_intelligence_rung(entry.get("risk_rung")) {
            out.push_str(&format!(
                " Risk `--coding-agent {backend} {}`.",
                risk.flags()
            ));
        }
    }
    if !out.is_empty() {
        out.push_str(" Take an other-backend rung only when the user, the plan or the approval pick named that backend. Otherwise follow the own-backend verdict above.");
    }
    out
}

/// Run a checkpoint: record it with the engine and print what to do. An
/// offered run prints the card's shape, an automatic one the verdict.
pub(crate) fn cmd_offer(
    ws: &Workspace,
    run: CheckpointRun,
    kind: CheckpointKind,
) -> Result<(), BoxError> {
    let thread_id = own_thread_id()?;
    let output = offer_for_thread(ws, &thread_id, &run, kind)?;
    println!("{output}");
    Ok(())
}

fn offer_for_thread(
    ws: &Workspace,
    thread_id: &str,
    run: &CheckpointRun,
    kind: CheckpointKind,
) -> Result<String, BoxError> {
    let body = post_checkpoint(ws, thread_id, run, kind)?;
    if kind == CheckpointKind::Offered {
        let reading = match parse_reading(&body) {
            ContextReading::Read {
                inputs,
                can_hand_off,
                pays,
                stay_reason,
                ceiling,
                implementer,
                ..
            } => {
                let ladder = if can_hand_off {
                    Some(Box::new(crate::intelligence_ladder::read_for_thread(
                        ws, thread_id,
                    )?))
                } else {
                    None
                };
                ContextReading::Read {
                    inputs,
                    can_hand_off,
                    pays,
                    stay_reason,
                    ceiling,
                    implementer,
                    ladder,
                }
            }
            ContextReading::Unknown => {
                return Err(
                    "The engine returned a checkpoint response without a `handoff` verdict.".into(),
                );
            }
        };
        Ok(crate::planned::card_shape(reading, &run.flags()))
    } else {
        if body.get("handoff").is_none() {
            return Err(
                "The engine returned a checkpoint response without a `handoff` verdict.".into(),
            );
        }
        let verdict = parse_verdict(&body);
        let other = other_backend_text(&body, &verdict);
        Ok(format!(
            "{}{}",
            automatic_text(&verdict, &EstimateInputs::parse(&body), run),
            other
        ))
    }
}

/// POST the run for `thread_id`. Propagates transport, refusal, and decode
/// errors so a broken or timed-out checkpoint never degrades silently into
/// "unavailable".
fn post_checkpoint(
    ws: &Workspace,
    thread_id: &str,
    run: &CheckpointRun,
    kind: CheckpointKind,
) -> Result<serde_json::Value, BoxError> {
    let url = format!(
        "{}/api/v1/threads/{thread_id}/handoff-checkpoints",
        ws.base_url()
    );
    let started = std::time::Instant::now();
    let resp = http_client()?
        .post(&url)
        .json(&checkpoint_body(run, kind))
        .send_with_connect_retry()
        .map_err(|e| format_request_error("POST", &url, &e, started.elapsed()))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let reason = resp.text().unwrap_or_default();
        return Err(refusal_text(status, &reason).into());
    }
    resp.json()
        .map_err(|e| format!("POST {url} returned a non-JSON body: {e}").into())
}

/// What to print when the engine answers a checkpoint with a failure. A 404
/// with no body is the router's own answer for an unknown route, so the engine
/// is older than this CLI. A refused thread carries a JSON body.
fn refusal_text(status: reqwest::StatusCode, body: &str) -> String {
    if status == reqwest::StatusCode::NOT_FOUND && body.trim().is_empty() {
        return format!(
            "The checkpoint was refused ({status}): the running engine has no such route. \
             It is likely older than this CLI. Run the checkpoint again after the next \
             switch to the new version."
        );
    }
    format!("The checkpoint was refused ({status}): {body}")
}

/// The `POST /api/v1/threads/:id/successor` body for an agent's handoff.
pub(crate) fn start_body(
    narrative: String,
    choice: ImplementerChoice,
    at: Option<CheckpointRun>,
) -> serde_json::Value {
    let mut body = serde_json::json!({ "narrative": narrative });
    for (key, value) in at.iter().flat_map(CheckpointRun::start_fields) {
        body[key] = value.into();
    }
    if let Some(agent) = choice.coding_agent {
        body["coding_agent"] = agent.as_wire().into();
    }
    if let Some(model) = choice.model {
        body["coding_agent_model"] = model.into();
    }
    if let Some(effort) = choice.reasoning_effort {
        body["reasoning_effort"] = effort.into();
    }
    body
}

/// What `successor start` prints once the engine recorded the handoff.
pub(crate) fn started_text(body: &serde_json::Value) -> String {
    let runs_on = parse_implementer(&body["implementer"])
        .map(|implementer| format!(" It runs on {}.", implementer.describe()))
        .unwrap_or_default();
    if body["starts"] == "now" {
        format!("The successor session is starting in this thread.{runs_on}")
    } else if body["starts"] == "on-next-input" {
        format!(
            "The successor session starts in this thread on its next input: a message, a \
             finished task or a wake.{runs_on} End your turn now, with no question: the new \
             session reads your narrative first."
        )
    } else {
        format!(
            "The successor session starts in this thread once this turn ends.{runs_on} End your \
             turn now: the new session reads your narrative first and carries on from its next \
             step."
        )
    }
}

/// POST the narrative and print what happens next. The engine checks the
/// narrative's sections and the implementer.
pub(crate) fn cmd_start(
    ws: &Workspace,
    narrative_path: &std::path::Path,
    choice: ImplementerChoice,
    at: Option<CheckpointRun>,
) -> Result<(), BoxError> {
    let narrative = std::fs::read_to_string(narrative_path).map_err(|e| {
        format!(
            "Could not read the handoff narrative {}: {e}",
            narrative_path.display()
        )
    })?;
    let thread_id = own_thread_id()?;
    let url = format!("{}/api/v1/threads/{thread_id}/successor", ws.base_url());
    let chosen_backend = choice.coding_agent;
    let started = std::time::Instant::now();
    let resp = http_client()?
        .post(&url)
        .json(&start_body(narrative, choice, at))
        .send_with_connect_retry()
        .map_err(|e| format_request_error("POST", &url, &e, started.elapsed()))?;
    let status = resp.status();
    let body: serde_json::Value = resp
        .json()
        .map_err(|e| format!("POST {url} returned {status} with a non-JSON body: {e}"))?;
    if !status.is_success() {
        let message = body
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("no reason given");
        // The ladder of the backend the pick named, else this thread's own.
        let ladder = (body["reason"] == crate::intelligence_ladder::OFF_LADDER_REASON)
            .then(|| match chosen_backend {
                Some(agent) => crate::intelligence_ladder::render_for_refusal(
                    &ws.base_url(),
                    None,
                    Some(agent.as_wire()),
                ),
                None => crate::intelligence_ladder::read_own(ws)
                    .ok()
                    .map(|l| l.render()),
            })
            .flatten()
            .map(|ladder| format!("\n\n{ladder}"))
            .unwrap_or_default();
        return Err(format!("The handoff was refused ({status}): {message}{ladder}").into());
    }
    println!("{}", started_text(&body));
    Ok(())
}

/// A thread's *implementer*, as the engine reports it. An unset model or
/// effort is the backend's own default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Implementer {
    pub(crate) coding_agent: String,
    pub(crate) model: Option<String>,
    pub(crate) reasoning_effort: Option<String>,
}

impl Implementer {
    /// One line naming all three, the way the card text quotes it.
    pub(crate) fn describe(&self) -> String {
        format!(
            "{} with model {} at {} effort",
            self.coding_agent,
            self.model.as_deref().unwrap_or("(the backend's default)"),
            self.reasoning_effort
                .as_deref()
                .unwrap_or("(the backend's default)"),
        )
    }
}

fn parse_implementer(value: &serde_json::Value) -> Option<Implementer> {
    let text = |key: &str| value.get(key).and_then(|v| v.as_str()).map(str::to_string);
    Some(Implementer {
        coding_agent: text("coding_agent")?,
        model: text("model"),
        reasoning_effort: text("reasoning_effort"),
    })
}

/// This thread's context at an offered checkpoint, as the engine decides it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ContextReading {
    Read {
        inputs: EstimateInputs,
        /// The thread may hand off at all. False when the engine did not
        /// say, so a card never offers a handoff it would refuse.
        can_hand_off: bool,
        /// The handoff estimate says a fresh session pays here. False when
        /// the engine could not make a reading.
        pays: bool,
        /// Why it does not pay. `None` when it pays, or no known reason came.
        stay_reason: Option<StayReason>,
        /// The card recommends a fresh session for this reason, whatever
        /// `pays` says.
        ceiling: Option<CeilingReason>,
        /// `None` when the engine did not report one.
        implementer: Option<Implementer>,
        /// This thread's intelligence ladder. `None` when it was not read.
        ladder: Option<Box<crate::intelligence_ladder::Ladder>>,
    },
    /// The engine could not be asked, or did not answer.
    Unknown,
}

/// Read a checkpoint run's answer for the offered card. The ladder is read
/// separately, so it is `None` here.
pub(crate) fn parse_reading(body: &serde_json::Value) -> ContextReading {
    if body.get("handoff").is_none() {
        return ContextReading::Unknown;
    }
    ContextReading::Read {
        inputs: EstimateInputs::parse(body),
        can_hand_off: body.get("can_hand_off").and_then(|v| v.as_bool()) == Some(true),
        pays: body["handoff"].get("pays").and_then(|v| v.as_bool()) == Some(true),
        stay_reason: StayReason::parse(body),
        ceiling: CeilingReason::parse(&body["handoff"]),
        implementer: body.get("implementer").and_then(parse_implementer),
        ladder: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(name: &str, progress: Option<&str>) -> CheckpointRun {
        CheckpointRun {
            name: name.into(),
            progress: progress.map(str::to_string),
        }
    }

    fn answer(pays: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "input_tokens": 240000, "can_hand_off": true,
            "implementer": {"coding_agent": "claude-code", "model": "claude-opus-5-5", "reasoning_effort": null},
            "handoff": {"name": "plan-approval", "pays": pays},
        })
    }

    /// I1: the offered card reads the engine's pays flag, never the size.
    #[test]
    fn the_offered_reading_is_the_engines_verdict() {
        let ContextReading::Read {
            inputs,
            can_hand_off,
            pays,
            stay_reason: None,
            ceiling,
            implementer: Some(implementer),
            ladder: None,
        } = parse_reading(&answer(false.into()))
        else {
            panic!("no reading");
        };
        assert_eq!(inputs.context_tokens, Some(240_000));
        assert!(can_hand_off);
        assert!(!pays, "a large context the estimate rejects does not pay");
        assert_eq!(
            ceiling, None,
            "an engine that sends no flag is under the ceiling"
        );
        let mut past = answer(false.into());
        past["handoff"]["past_ceiling"] = true.into();
        assert!(matches!(
            parse_reading(&past),
            ContextReading::Read {
                ceiling: Some(CeilingReason::Past),
                pays: false,
                ..
            }
        ));
        let mut ahead = answer(true.into());
        for flag in ["near_ceiling", "reaches_ceiling"] {
            ahead["handoff"]["estimate"] = serde_json::json!({ flag: true });
            assert!(
                matches!(
                    parse_reading(&ahead),
                    ContextReading::Read {
                        ceiling: Some(CeilingReason::Ahead),
                        pays: true,
                        ..
                    }
                ),
                "{flag}"
            );
        }
        assert_eq!(
            implementer.describe(),
            "claude-code with model claude-opus-5-5 at (the backend's default) effort"
        );
        assert!(matches!(
            parse_reading(&answer(true.into())),
            ContextReading::Read { pays: true, .. }
        ));
        assert!(matches!(
            parse_reading(&answer(serde_json::Value::Null)),
            ContextReading::Read { pays: false, .. }
        ));
        let mut closed = answer(true.into());
        closed["can_hand_off"] = serde_json::Value::Null;
        assert!(matches!(
            parse_reading(&closed),
            ContextReading::Read {
                can_hand_off: false,
                ..
            }
        ));
        assert_eq!(
            parse_reading(&serde_json::json!({"input_tokens": 5})),
            ContextReading::Unknown,
            "a body with no verdict is unknown"
        );
    }

    /// Only what the user picked goes on the wire: an omitted field is the
    /// engine's to carry over.
    #[test]
    fn the_start_body_names_only_the_chosen_fields() {
        assert_eq!(
            start_body("n".into(), ImplementerChoice::default(), None),
            serde_json::json!({"narrative": "n"})
        );
        let chosen = ImplementerChoice {
            coding_agent: Some(crate::CliCodingAgent::Codex),
            model: Some("gpt-5.6-sol".into()),
            reasoning_effort: Some("high".into()),
        };
        assert_eq!(
            start_body("n".into(), chosen, None),
            serde_json::json!({
                "narrative": "n",
                "coding_agent": "codex",
                "coding_agent_model": "gpt-5.6-sol",
                "reasoning_effort": "high",
            })
        );
    }

    #[test]
    fn the_start_body_names_the_checkpoint() {
        assert_eq!(
            start_body(
                "n".into(),
                ImplementerChoice::default(),
                Some(run("phase-commit", Some("2/5")))
            ),
            serde_json::json!({
                "narrative": "n", "checkpoint": "phase-commit", "progress": "2/5",
            })
        );
    }

    /// The agent ends its turn so the session can start; a caller outside a
    /// turn is told it is starting.
    #[test]
    fn the_start_text_says_when_the_session_starts() {
        let implementer = serde_json::json!({"coding_agent": "codex", "model": "gpt-5.6-sol"});
        let after = started_text(
            &serde_json::json!({"starts": "after-this-turn", "implementer": implementer}),
        );
        assert!(after.contains("once this turn ends"), "{after}");
        assert!(after.contains("End your turn now"), "{after}");
        assert!(after.contains("codex with model gpt-5.6-sol"), "{after}");
        let now = started_text(&serde_json::json!({"starts": "now"}));
        assert!(now.contains("is starting"), "{now}");
        assert!(!now.contains("End your turn"), "{now}");
        let next = started_text(&serde_json::json!({"starts": "on-next-input"}));
        assert!(next.contains("on its next input"), "{next}");
        assert!(next.contains("End your turn now"), "{next}");
    }

    #[test]
    fn the_checkpoint_body_names_the_run_and_its_kind() {
        let automatic = |default_floor| CheckpointKind::Automatic { default_floor };
        assert_eq!(
            checkpoint_body(&run("root-cause", None), automatic(false)),
            serde_json::json!({"name": "root-cause"})
        );
        assert_eq!(
            checkpoint_body(&run("plan-approval", Some("0/4")), CheckpointKind::Offered),
            serde_json::json!({"name": "plan-approval", "progress": "0/4", "offered": true})
        );
        assert_eq!(
            checkpoint_body(&run("pre-harden", None), automatic(true)),
            serde_json::json!({"name": "pre-harden", "default_floor": true})
        );
    }

    #[test]
    fn a_bodiless_404_names_a_stale_engine_and_a_refused_thread_does_not() {
        use reqwest::StatusCode;
        let unknown_route = refusal_text(StatusCode::NOT_FOUND, "");
        assert!(
            unknown_route.contains("older than this CLI"),
            "{unknown_route}"
        );

        let refused = refusal_text(
            StatusCode::NOT_FOUND,
            r#"{"error":"Thread 1234 does not exist"}"#,
        );
        assert!(refused.contains("Thread 1234 does not exist"), "{refused}");
        assert!(!refused.contains("older than this CLI"), "{refused}");

        let other = refusal_text(StatusCode::FORBIDDEN, "");
        assert!(!other.contains("older than this CLI"), "{other}");
    }

    /// I1: the verdict is read from the engine's fields, never computed.
    #[test]
    fn the_verdict_is_read_never_recomputed() {
        let body = |pays: serde_json::Value| {
            serde_json::json!({"handoff": {
                "name": "pre-harden", "pays": pays,
                "estimate": {"saving_usd": 1.5, "cost_usd": 0.4},
            }})
        };
        assert_eq!(parse_verdict(&body(true.into())), pays());
        assert_eq!(
            parse_verdict(&body(false.into())),
            AutomaticVerdict::DoesNotPay(None)
        );
        assert_eq!(
            parse_verdict(&body(serde_json::Value::Null)),
            AutomaticVerdict::Unknown
        );
        assert_eq!(
            parse_verdict(&serde_json::json!({"input_tokens": 5})),
            AutomaticVerdict::Unknown
        );
    }

    /// Each reason an engine names for staying, and the words that must say so.
    const STAY_REASONS: [(&str, &str); 4] = [
        (
            "small-context",
            "his session holds 73k tokens, and Lucidos never recommends a fresh session at or \
             under 100k",
        ),
        (
            "costs-more",
            "fresh session saves about $0.20 here and costs about $0.80",
        ),
        ("open-change", "his thread holds an open change"),
        ("already-handed-off", "his thread has already handed off"),
    ];

    fn staying(reason: Option<&str>) -> serde_json::Value {
        let mut body = serde_json::json!({
            "input_tokens": 73_400, "can_hand_off": true,
            "handoff": {
                "name": "phase-commit", "pays": false,
                "estimate": {"saving_usd": 0.2, "cost_usd": 0.8, "floor_tokens": 100_000},
            },
        });
        if let Some(reason) = reason {
            body["handoff"]["stay_reason"] = reason.into();
        }
        body
    }

    #[test]
    fn carrying_on_names_the_engines_reason() {
        let text = |body: &serde_json::Value| text_of(body, &run("phase-commit", Some("2/5")));
        for (reason, words) in STAY_REASONS {
            let carry_on = text(&staying(Some(reason)));
            assert!(
                carry_on.starts_with("Carry on in this session and ask nothing: "),
                "{carry_on}"
            );
            assert!(carry_on.contains(words), "{reason}: {carry_on}");
            assert!(!carry_on.contains("does not pay"), "{reason}: {carry_on}");

            let mut with_risk_rung = staying(Some(reason));
            with_risk_rung["handoff"]["risk_rung"] =
                serde_json::json!({"model": "risk-model", "effort": "high"});
            let risk_only = text(&with_risk_rung);
            assert!(
                risk_only.contains("unless the change is"),
                "{reason}: {risk_only}"
            );
            assert!(risk_only.contains(words), "{reason}: {risk_only}");
        }
        let mut no_figures = staying(Some("small-context"));
        no_figures["handoff"]["estimate"] = serde_json::Value::Null;
        for body in [staying(None), staying(Some("a-later-reason")), no_figures] {
            assert_eq!(
                text(&body),
                "Carry on in this session and ask nothing: the handoff estimate says a fresh \
                 session does not pay here. This session holds 73k tokens."
            );
        }
    }

    #[test]
    fn the_offered_card_names_the_engines_reason_and_asks_for_a_new_reading() {
        let ladder = serde_json::json!({
            "surface": "claude-code",
            "rungs": [{"model": "m-a", "effort": "low"}],
            "current": {"model": "m-a", "effort": "low", "position": null},
        });
        let card = |body: &serde_json::Value, flags: &str| {
            let mut reading = parse_reading(body);
            if let ContextReading::Read { ladder: slot, .. } = &mut reading {
                *slot = Some(Box::new(
                    crate::intelligence_ladder::Ladder::parse(&ladder).unwrap(),
                ));
            }
            crate::planned::card_shape(reading, flags)
        };
        for flags in ["--at plan-approval --progress 0/3", "--at successor-choice"] {
            for (reason, words) in STAY_REASONS {
                let text = card(&staying(Some(reason)), flags);
                assert!(text.lines().last().unwrap().contains(words), "{text}");
                assert!(!text.contains("does not pay here"), "{text}");
            }
            let text = card(&staying(None), flags);
            assert!(text.contains("does not pay here"), "{text}");
            assert!(
                text.contains(&format!("`lucidos successor offer --ask {flags}`")),
                "{text}"
            );
            assert!(text.contains("just before you ask"), "{text}");

            let mut handed_off = staying(Some("already-handed-off"));
            handed_off["can_hand_off"] = false.into();
            let text = card(&handed_off, flags);
            assert!(
                text.contains("Offer no handoff: this thread has already handed off."),
                "{text}"
            );
        }
    }

    fn text_of(body: &serde_json::Value, run: &CheckpointRun) -> String {
        automatic_text(&parse_verdict(body), &EstimateInputs::parse(body), run)
    }

    fn with_inputs(pays: bool, flag: &str, ceiling: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "input_tokens": 197_400, "can_hand_off": true,
            "handoff": {
                "name": "plan-approval", "pays": pays,
                "estimate": {
                    "saving_usd": 1.0, "cost_usd": 1.01, "calls_left": 60.14,
                    "fresh_tokens": 123_567.0, "ceiling": ceiling, flag: true,
                },
            },
        })
    }

    #[test]
    fn a_checkpoint_prints_its_inputs_for_a_stay_and_a_handoff() {
        let checkpoint = run("plan-approval", Some("0/2"));
        let sizes = "About 60 calls left. A fresh session starts near 123k tokens. This session \
                     holds 197k";
        for (ceiling, end) in [
            (
                serde_json::json!({"tokens": 300_000}),
                " of its 300k context ceiling.",
            ),
            (
                serde_json::json!({"tokens": 190_000}),
                ", past its 190k context ceiling.",
            ),
            ("off".into(), ", and no context ceiling applies."),
            (
                "unknown".into(),
                ", and its context window is unknown, so its ceiling is too.",
            ),
            (serde_json::Value::Null, " tokens."),
            ("a-later-ceiling".into(), " tokens."),
        ] {
            let words = format!("{sizes}{end}");
            for pays in [false, true] {
                let mut body = with_inputs(pays, "unused", ceiling.clone());
                let text = text_of(&body, &checkpoint);
                assert!(text.contains(&words), "{pays} {ceiling}: {text}");
                assert_eq!(text.contains("Hand off now"), pays, "{text}");

                body["handoff"]["risk_rung"] =
                    serde_json::json!({"model": "risk-model", "effort": "high"});
                let text = text_of(&body, &checkpoint);
                assert!(text.contains(&words), "{pays} {ceiling}, risk: {text}");
            }
        }
    }

    #[test]
    fn an_older_engine_keeps_its_reason_and_gains_no_made_up_number() {
        let checkpoint = run("plan-approval", None);
        let mut older = with_inputs(true, "reaches_ceiling", serde_json::Value::Null);
        for field in ["calls_left", "fresh_tokens", "ceiling"] {
            older["handoff"]["estimate"]
                .as_object_mut()
                .unwrap()
                .remove(field);
        }
        older.as_object_mut().unwrap().remove("input_tokens");
        let text = text_of(&older, &checkpoint);
        assert!(
            text.starts_with(&format!("{} {HAND_OFF_NOW}", CeilingReason::Ahead.lead())),
            "{text}"
        );
    }

    #[test]
    fn a_checkpoint_counts_one_call_in_the_singular() {
        let inputs = |calls_left| EstimateInputs {
            calls_left: Some(calls_left),
            ..EstimateInputs::default()
        };
        assert_eq!(inputs(1.2).describe(), " About 1 call left.");
        assert_eq!(inputs(0.0).describe(), " About 0 calls left.");
    }

    fn checkpoints() -> [CheckpointRun; 2] {
        [run("pre-harden", None), run("phase-commit", Some("2/5"))]
    }

    fn pays() -> AutomaticVerdict {
        AutomaticVerdict::HandOff {
            on: HandoffOn::ThisImplementer {
                saving_usd: Some(1.5),
                cost_usd: Some(0.4),
            },
            risk_rung: None,
            ceiling: None,
        }
    }

    /// An engine answer from a run that declared the default floor. The
    /// rung names are opaque here: the CLI only echoes them.
    fn floor_answer(pays: bool, floor: bool, risk: bool) -> serde_json::Value {
        let mut handoff = serde_json::json!({
            "name": "pre-harden", "pays": pays,
            "estimate": {"saving_usd": 1.5, "cost_usd": 0.4},
        });
        if floor {
            handoff["floor_rung"] = serde_json::json!({"model": "floor-model", "effort": "e2"});
        }
        if risk {
            handoff["risk_rung"] = serde_json::json!({"model": "risk-model", "effort": "e3"});
        }
        serde_json::json!({ "handoff": handoff })
    }

    fn rung(model: &str, effort: &str) -> OfferedIntelligenceRung {
        OfferedIntelligenceRung {
            model: model.into(),
            effort: effort.into(),
        }
    }

    /// I6: the rungs come from the engine's answer, and a floor rung wins
    /// over this thread's implementer whether or not the run pays.
    #[test]
    fn the_rungs_are_read_from_the_engine() {
        for pays in [true, false] {
            assert_eq!(
                parse_verdict(&floor_answer(pays, true, true)),
                AutomaticVerdict::HandOff {
                    on: HandoffOn::FloorRung(rung("floor-model", "e2")),
                    risk_rung: Some(rung("risk-model", "e3")),
                    ceiling: None,
                }
            );
        }
        assert_eq!(
            parse_verdict(&floor_answer(true, false, true)),
            AutomaticVerdict::HandOff {
                on: HandoffOn::ThisImplementer {
                    saving_usd: Some(1.5),
                    cost_usd: Some(0.4)
                },
                risk_rung: Some(rung("risk-model", "e3")),
                ceiling: None,
            }
        );
        assert_eq!(
            parse_verdict(&floor_answer(false, false, true)),
            AutomaticVerdict::RiskRungOnly {
                risk_rung: rung("risk-model", "e3"),
                stay: None,
            }
        );
        let mut half = floor_answer(false, true, false);
        half["handoff"]["floor_rung"] = serde_json::json!({"model": "floor-model"});
        assert_eq!(
            parse_verdict(&half),
            AutomaticVerdict::DoesNotPay(None),
            "a rung with no effort is no rung"
        );
    }

    /// I6: a floor rung hands off on the engine's flags, even when the run
    /// does not pay. The risk rung is the named alternative.
    #[test]
    fn a_floor_rung_hands_off_on_the_engines_flags() {
        for checkpoint in checkpoints() {
            let text = text_of(&floor_answer(false, true, true), &checkpoint);
            assert!(text.contains("Hand off now and ask nothing"), "{text}");
            assert!(text.contains("in the current worktree"), "{text}");
            assert!(text.contains("`.lucidos/handoff.md`"), "{text}");
            assert!(
                text.contains(&format!(
                    "lucidos successor start --narrative .lucidos/handoff.md {} --coding-agent-model \
                     floor-model --reasoning-effort e2`",
                    checkpoint.flags()
                )),
                "{text}"
            );
            assert!(
                text.contains("`--coding-agent-model risk-model --reasoning-effort e3` instead"),
                "{text}"
            );
            assert!(text.contains("security work"), "{text}");
            assert!(text.contains("costly one-way door"), "{text}");
            assert!(!text.contains("with no other flags"), "{text}");
        }
    }

    /// A paying run with only a risk rung keeps this thread's implementer,
    /// and names the risk rung's flags as the alternative.
    #[test]
    fn a_paying_handoff_names_the_risk_rung_as_the_alternative() {
        let text = text_of(&floor_answer(true, false, true), &run("pre-harden", None));
        assert!(text.contains("pays here"), "{text}");
        assert!(text.contains("with no other flags"), "{text}");
        assert!(
            text.contains("`--coding-agent-model risk-model --reasoning-effort e3` instead"),
            "{text}"
        );
    }

    /// With only a risk rung, the default is to carry on, and the handoff is
    /// conditional on the two tests. It never asks the owner.
    #[test]
    fn a_risk_rung_alone_carries_on_unless_a_test_passes() {
        let text = text_of(&floor_answer(false, false, true), &run("pre-harden", None));
        assert!(
            text.starts_with("Carry on in this session and ask nothing, unless the change"),
            "{text}"
        );
        assert!(text.contains("security work"), "{text}");
        assert!(
            text.contains("--coding-agent-model risk-model --reasoning-effort e3`"),
            "{text}"
        );
        assert!(!text.contains("ask-permission"), "{text}");

        let mut sized = with_inputs(false, "unused", "off".into());
        sized["handoff"]["risk_rung"] =
            serde_json::json!({"model": "risk-model", "effort": "high"});
        let text = text_of(&sized, &run("pre-harden", None));
        assert!(
            text.contains(&format!("{RISK_TESTS}. Then hand off on the risk rung")),
            "the handoff follows its condition: {text}"
        );
        assert!(text.ends_with("no context ceiling applies."), "{text}");
    }

    /// No automatic checkpoint names an implementer flag or a plan card's
    /// option, whatever the verdict.
    #[test]
    fn an_automatic_checkpoint_never_names_an_implementer_or_asks() {
        for checkpoint in checkpoints() {
            for verdict in [
                pays(),
                AutomaticVerdict::DoesNotPay(None),
                AutomaticVerdict::Unknown,
            ] {
                let text = automatic_text(&verdict, &EstimateInputs::default(), &checkpoint);
                for banned in [
                    "--coding-agent",
                    "--reasoning-effort",
                    "Implement in a",
                    "AskUserQuestion",
                    "ask-permission",
                ] {
                    assert!(!text.contains(banned), "{banned}: {text}");
                }
            }
        }
    }

    /// I7: a reading that does not pay, or could not be made, carries on and
    /// asks nothing.
    #[test]
    fn a_reading_that_does_not_pay_carries_on() {
        for checkpoint in checkpoints() {
            for verdict in [
                AutomaticVerdict::DoesNotPay(None),
                AutomaticVerdict::Unknown,
            ] {
                let text = automatic_text(&verdict, &EstimateInputs::default(), &checkpoint);
                assert!(text.starts_with("Carry on in this session and ask nothing"));
                assert!(!text.contains("lucidos successor start"), "{text}");
            }
        }
    }

    /// I7: a paying handoff hands off in place and asks nothing.
    #[test]
    fn a_paying_handoff_hands_off_without_asking() {
        for checkpoint in checkpoints() {
            let text = automatic_text(&pays(), &EstimateInputs::default(), &checkpoint);
            assert!(text.contains("Hand off now and ask nothing"), "{text}");
            assert!(
                text.contains(&format!(
                    "lucidos successor start --narrative .lucidos/handoff.md {}`, with no other flags",
                    checkpoint.flags()
                )),
                "{text}"
            );
            assert!(text.contains("remaining checkpoint instructions"), "{text}");
            assert!(text.contains("End your turn"), "{text}");
        }
    }

    /// ADR 0951: a ceiling ahead is the reason given, with no dollar figures
    /// that would argue against it.
    #[test]
    fn a_ceiling_ahead_hands_off_and_names_no_figures() {
        for floor in [false, true] {
            let mut answer = floor_answer(true, floor, false);
            answer["handoff"]["estimate"]["saving_usd"] = 0.2.into();
            answer["handoff"]["estimate"]["cost_usd"] = 0.8.into();
            answer["handoff"]["estimate"]["near_ceiling"] = true.into();
            for checkpoint in checkpoints() {
                let text = text_of(&answer, &checkpoint);
                assert!(text.contains("Hand off now and ask nothing"), "{text}");
                assert!(
                    text.contains("would take this session past its context ceiling"),
                    "{text}"
                );
                assert!(!text.contains("This session is past"), "{text}");
                assert!(!text.contains('$'), "{text}");
                assert_eq!(text.contains("floor-model"), floor, "{text}");
            }
        }
    }

    /// ADR 0629: past the context ceiling a checkpoint hands off whatever
    /// `pays` says, on this thread's implementer and with no estimate figures.
    #[test]
    fn past_the_ceiling_a_checkpoint_hands_off_whatever_pays() {
        for pays in [
            serde_json::Value::from(true),
            false.into(),
            serde_json::Value::Null,
        ] {
            let mut answer = floor_answer(false, false, false);
            answer["handoff"]["pays"] = pays.clone();
            answer["handoff"]["past_ceiling"] = true.into();
            let verdict = parse_verdict(&answer);
            assert!(
                matches!(
                    verdict,
                    AutomaticVerdict::HandOff {
                        on: HandoffOn::ThisImplementer { .. },
                        risk_rung: None,
                        ceiling: Some(CeilingReason::Past),
                    }
                ),
                "{pays}: {verdict:?}"
            );
            for checkpoint in checkpoints() {
                let text = automatic_text(&verdict, &EstimateInputs::default(), &checkpoint);
                assert!(text.starts_with(&CeilingReason::Past.lead()), "{text}");
                assert!(text.contains("Hand off now and ask nothing"), "{text}");
                assert!(
                    text.contains(&format!(
                        "lucidos successor start --narrative .lucidos/handoff.md {}`, with no other flags",
                        checkpoint.flags()
                    )),
                    "{text}"
                );
                assert!(!text.contains("pays here"), "{text}");
                assert!(!text.contains("$"), "{text}");
            }
        }
    }

    /// Past the ceiling with a floor rung, the checkpoint hands off on the
    /// floor rung and names the ceiling first. The risk rung stays the
    /// alternative.
    #[test]
    fn past_the_ceiling_a_floor_rung_still_names_its_flags() {
        let mut answer = floor_answer(false, true, true);
        answer["handoff"]["past_ceiling"] = true.into();
        let text = text_of(&answer, &run("pre-harden", None));
        assert!(text.starts_with(&CeilingReason::Past.lead()), "{text}");
        assert!(text.contains("hand off on the floor rung"), "{text}");
        assert!(
            text.contains("--coding-agent-model floor-model --reasoning-effort e2`"),
            "{text}"
        );
        assert!(
            text.contains("`--coding-agent-model risk-model --reasoning-effort e3` instead"),
            "{text}"
        );
    }
    #[test]
    fn automatic_other_backend_flags_need_an_actionable_handoff() {
        let mut body = serde_json::json!({"can_hand_off":true,"handoff":{"other_backends":[{
            "coding_agent":"codex", "floor_rung":{"model":"model-a","effort":"medium"},
            "risk_rung":{"model":"model-b","effort":"high"}
        }]}});
        let verdict = AutomaticVerdict::RiskRungOnly {
            risk_rung: OfferedIntelligenceRung {
                model: "own".into(),
                effort: "medium".into(),
            },
            stay: None,
        };
        let text = other_backend_text(&body, &verdict);
        assert!(text.contains(
            "--coding-agent codex --coding-agent-model model-a --reasoning-effort medium"
        ));
        assert!(text
            .contains("--coding-agent codex --coding-agent-model model-b --reasoning-effort high"));
        assert!(
            text.contains("only when the user, the plan or the approval pick named that backend")
        );
        assert!(other_backend_text(&body, &AutomaticVerdict::DoesNotPay(None)).is_empty());
        body["handoff"]["other_backends"] = serde_json::json!([
            {"coding_agent":"pi", "floor_rung":{"model":"model-p","effort":"medium"}},
            {"coding_agent":"unknown-agent", "floor_rung":{"model":"model-u","effort":"low"}}
        ]);
        let text = other_backend_text(&body, &verdict);
        assert!(text.contains(
            "Other backend pi: floor `--coding-agent pi --coding-agent-model model-p --reasoning-effort medium`."
        ), "{text}");
        assert!(!text.contains("unknown-agent"), "{text}");
        body["can_hand_off"] = false.into();
        assert!(other_backend_text(&body, &verdict).is_empty());
    }

    fn spawn_stub_responses(responses: Vec<(&'static str, &'static str)>) -> Workspace {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for (status, body) in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        Workspace {
            root: std::path::PathBuf::from("/tmp/test-ws"),
            api_port: port,
            proto: "http".to_string(),
            api_base_override: None,
        }
    }

    #[test]
    fn a_checkpoint_request_that_gets_no_answer_names_the_request_and_its_cause() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                drop(stream);
            }
        });
        let ws = Workspace {
            root: std::path::PathBuf::from("/tmp/test-ws"),
            api_port: port,
            proto: "http".to_string(),
            api_base_override: None,
        };
        let thread = "00000000-0000-0000-0000-000000000001";
        let err = offer_for_thread(
            &ws,
            thread,
            &run("plan-approval", Some("0/3")),
            CheckpointKind::Automatic {
                default_floor: false,
            },
        )
        .expect_err("a dropped connection must fail, never read as no estimate")
        .to_string();
        assert!(
            err.contains(&format!(
                "POST http://127.0.0.1:{port}/api/v1/threads/{thread}/handoff-checkpoints"
            )),
            "{err}"
        );
        assert!(
            err.contains("failed after"),
            "names how long it waited: {err}"
        );
    }

    #[test]
    fn offer_propagates_checkpoint_refusal_bad_json_missing_verdict_and_ladder_error() {
        let thread = "00000000-0000-0000-0000-000000000001";
        let checkpoint = run("plan-approval", Some("0/3"));

        let ws = spawn_stub_responses(vec![("500 Internal Server Error", r#"{"error":"boom"}"#)]);
        let err = offer_for_thread(&ws, thread, &checkpoint, CheckpointKind::Offered)
            .expect_err("500 must fail instead of falling back to unavailable");
        assert!(err.to_string().contains("500"), "{err}");
        assert!(err.to_string().contains("boom"), "{err}");

        let ws = spawn_stub_responses(vec![("200 OK", "not-json")]);
        let err = offer_for_thread(
            &ws,
            thread,
            &checkpoint,
            CheckpointKind::Automatic {
                default_floor: false,
            },
        )
        .expect_err("non-JSON must fail");
        assert!(err.to_string().contains("non-JSON"), "{err}");

        let ws = spawn_stub_responses(vec![("200 OK", r#"{"can_hand_off":true}"#)]);
        let err = offer_for_thread(&ws, thread, &checkpoint, CheckpointKind::Offered)
            .expect_err("missing handoff verdict must fail");
        assert!(err.to_string().contains("handoff"), "{err}");

        let ws = spawn_stub_responses(vec![
            (
                "200 OK",
                r#"{"can_hand_off":true,"handoff":{"name":"plan-approval","pays":true}}"#,
            ),
            ("503 Service Unavailable", r#"{"error":"ladder down"}"#),
        ]);
        let err = offer_for_thread(&ws, thread, &checkpoint, CheckpointKind::Offered)
            .expect_err("ladder error must fail instead of hiding handoff options");
        assert!(err.to_string().contains("503"), "{err}");

        let ws = spawn_stub_responses(vec![(
            "200 OK",
            r#"{"can_hand_off":false,"handoff":{"name":"plan-approval","pays":false}}"#,
        )]);
        let text = offer_for_thread(&ws, thread, &checkpoint, CheckpointKind::Offered)
            .expect("explicit can_hand_off=false is a valid engine verdict");
        assert!(text.contains("Offer no handoff"), "{text}");
    }
}
