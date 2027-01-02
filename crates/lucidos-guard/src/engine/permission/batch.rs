use std::collections::HashMap;
use std::sync::Arc;

use uuid::Uuid;

use super::item_text::{tool_card_text, ItemText};
use super::legacy::{self, LegacyCard, LegacyLane, LegacyPick};
use super::{
    prepare::prepare_request, Action, GrantBreadth, Holder, Lifetime, PermissionCardText,
    PermissionChoice, PermissionRequest, PickedBy, RequestCard, RequestOption, Resolution,
};
use crate::engine::command_guard::SideEffectCategory;
use crate::engine::event_bus::{BusEvent, EventBus};
use crate::engine::git_ops::{plan_approves, proposed_plan_binding, HumanInput, PlanBinding};
use crate::engine::thread_events::{AnswerKind, EventMeta, MessageOrigin, ThreadEvent};
use crate::engine::trigger_writes::{TriggerRegistryWriter, TriggerWrite};
use crate::ports::guard::{GuardAnswerResult, GuardHost};
use crate::scheduler::user_tasks::{BlockedRunAllow, TriggerGrantScope};
use crate::triggers::{TriggerConfig, TriggerRun};

pub type Triggers = std::sync::RwLock<HashMap<String, TriggerConfig>>;

const SHOWN_DIGEST_CHARS: usize = 12;

pub const MAX_BATCH_ITEMS: usize = 20;

/// The most text one card or trigger grant may add to a batch.
pub const MAX_ITEM_CHARS: usize = 4_000;

/// The most text a whole batch may show.
pub const MAX_BATCH_CHARS: usize = 20_000;

const QUESTION_EXCERPT_CHARS: usize = 120;

pub const MAX_WORKSPACES_PER_GROUP: usize = 200;

const SHOWN_SLUGS: usize = 3;

pub const RUN_LABEL: &str = "Run all";

const ALWAYS_ALLOW_REFUSAL: &str =
    "an Always allow is the owner's own tap on the card, never a batch item.";
pub const REFUSE_LABEL: &str = "Don't run";

pub use crate::engine::thread_events::permission::batch::{
    Batch, BatchItem, BatchItemOutcome, ClassifiedOrigin,
};
pub use crate::ports::guard::{BatchError, BatchItemRequest};

fn unreadable(e: impl std::fmt::Display) -> BatchError {
    BatchError::Unreadable(format!("The batch could not be built: {e}"))
}

pub struct OpenCard {
    tool_use_id: String,
    question: String,
    options: Vec<crate::engine::thread_events::QuestionOption>,
    multi_select: bool,
    permission_request: Option<PermissionRequest>,
    digest: String,
}

impl OpenCard {
    #[doc(hidden)]
    pub fn reply_options_for_test(
        &self,
    ) -> (&str, &[crate::engine::thread_events::QuestionOption]) {
        (&self.tool_use_id, &self.options)
    }

    fn from_payload(payload: &serde_json::Value) -> Option<Self> {
        let tool_use_id = payload.get("tool_use_id")?.as_str()?.to_string();
        let options = payload.get("options").cloned().unwrap_or_default();
        let question = payload.get("question").cloned().unwrap_or_default();
        let multi_select = payload
            .get("multi_select")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let request = payload
            .get("permission_request")
            .cloned()
            .unwrap_or_default();
        let permission_request: Option<PermissionRequest> =
            serde_json::from_value(request.clone()).ok()?;
        Some(Self {
            digest: sha256_hex(
                &serde_json::to_vec(&serde_json::json!({
                    "question": question,
                    "options": options,
                    "multi_select": multi_select,
                    "permission_request": request,
                }))
                .ok()?,
            ),
            tool_use_id,
            question: question.as_str().unwrap_or_default().to_string(),
            options: serde_json::from_value(options).unwrap_or_default(),
            multi_select,
            permission_request,
        })
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    crate::core::hex::hex_lower(&Sha256::digest(bytes))
}

pub use crate::engine::thread_events::permission::batch::items_digest;

pub async fn open_cards(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<Vec<OpenCard>, sqlx::Error> {
    let sql = format!(
        "SELECT uqa.payload FROM events uqa WHERE {} ORDER BY uqa.sequence DESC",
        crate::engine::question_park_sql::open_posted_card_sql("uqa", "$1"),
    );
    let payloads: Vec<serde_json::Value> = sqlx::query_scalar(&sql)
        .bind(thread_id.to_string())
        .fetch_all(pool)
        .await?;
    Ok(payloads.iter().filter_map(OpenCard::from_payload).collect())
}

pub async fn build_batch(
    pool: &sqlx::PgPool,
    triggers: &Triggers,
    raiser: Uuid,
    requests: &[BatchItemRequest],
) -> Result<Batch, BatchError> {
    if requests.is_empty() {
        return Err(BatchError::Refused(
            "A batch needs at least one item.".into(),
        ));
    }
    if requests.len() > MAX_BATCH_ITEMS {
        return Err(BatchError::Refused(format!(
            "A batch carries at most {MAX_BATCH_ITEMS} items, and this one has {}. Split it.",
            requests.len()
        )));
    }
    let mut items = Vec::with_capacity(requests.len());
    for (index, request) in requests.iter().enumerate() {
        let refused = |why: String| BatchError::Refused(format!("Item {}: {why}", index + 1));
        let item = match request {
            BatchItemRequest::CardAnswer {
                thread_id,
                tool_use_id,
                option,
            } => build_card_answer(pool, raiser, *thread_id, tool_use_id.as_deref(), option).await,
            BatchItemRequest::TriggerGrant {
                trigger,
                side_effects,
                coding_agents,
            } => build_trigger_grant(triggers, trigger, side_effects, *coding_agents),
            BatchItemRequest::WorkspaceClassification {
                workspaces,
                origin,
                evidence,
            } => build_classification(workspaces, *origin, evidence),
            BatchItemRequest::WorkspaceDeletion { workspaces } => {
                build_workspace_deletion(workspaces)
            }
        }
        .map_err(|e| match e {
            BatchError::Refused(why) => refused(why),
            other => other,
        })?;
        if let Some(why) = items.iter().find_map(|seen| duplicate(seen, &item)) {
            return Err(refused(why.into()));
        }
        items.push(item);
    }
    let digest = items_digest(&items).map_err(unreadable)?;
    Ok(Batch { items, digest })
}

fn duplicate(seen: &BatchItem, item: &BatchItem) -> Option<&'static str> {
    match (seen, item) {
        (
            BatchItem::CardAnswer {
                thread_id: a_thread,
                tool_use_id: a_card,
                ..
            },
            BatchItem::CardAnswer {
                thread_id: b_thread,
                tool_use_id: b_card,
                ..
            },
        ) if a_thread == b_thread && a_card == b_card => {
            Some("the batch already answers that card.")
        }
        (
            BatchItem::PermissionCardAnswer {
                thread_id: a_thread,
                request_id: a_card,
                ..
            },
            BatchItem::PermissionCardAnswer {
                thread_id: b_thread,
                request_id: b_card,
                ..
            },
        ) if a_thread == b_thread && a_card == b_card => {
            Some("the batch already answers that card.")
        }
        (
            BatchItem::TriggerGrant { trigger_id: a, .. },
            BatchItem::TriggerGrant { trigger_id: b, .. },
        ) if a == b => {
            Some("the batch already grants to that trigger. Name all its grants in one item.")
        }
        (
            BatchItem::WorkspaceClassification { workspaces: a, .. },
            BatchItem::WorkspaceClassification { workspaces: b, .. },
        ) if a.iter().any(|w| b.contains(w)) => {
            Some("the batch already classifies one of those workspaces.")
        }
        (
            BatchItem::WorkspaceDeletion { workspaces: a },
            BatchItem::WorkspaceDeletion { workspaces: b },
        ) if a.iter().any(|w| b.contains(w)) => {
            Some("the batch already deletes one of those workspaces.")
        }
        _ => None,
    }
}

fn build_classification(
    workspaces: &[String],
    origin: ClassifiedOrigin,
    evidence: &str,
) -> Result<BatchItem, BatchError> {
    let refused = |why: String| Err(BatchError::Refused(why));
    let evidence = evidence.trim();
    if evidence.is_empty() {
        return refused(
            "a classification needs evidence beyond the names, which the owner reads.".into(),
        );
    }
    validate_workspace_group(workspaces, "classification")?;
    Ok(BatchItem::WorkspaceClassification {
        workspaces: workspaces.to_vec(),
        origin,
        evidence: evidence.to_string(),
    })
}

fn build_workspace_deletion(workspaces: &[String]) -> Result<BatchItem, BatchError> {
    validate_workspace_group(workspaces, "deletion")?;
    Ok(BatchItem::WorkspaceDeletion {
        workspaces: workspaces.to_vec(),
    })
}

fn validate_workspace_group(workspaces: &[String], kind: &str) -> Result<(), BatchError> {
    if !(1..=MAX_WORKSPACES_PER_GROUP).contains(&workspaces.len()) {
        return Err(BatchError::Refused(format!(
            "a {kind} group names 1 to {MAX_WORKSPACES_PER_GROUP} workspaces, and this one names {}.",
            workspaces.len()
        )));
    }
    let mut seen = std::collections::HashSet::new();
    for slug in workspaces {
        if !crate::lucidos_gateway_constants::is_valid_workspace_id(slug) {
            return Err(BatchError::Refused(format!(
                "`{slug}` is not a workspace slug."
            )));
        }
        if !seen.insert(slug) {
            return Err(BatchError::Refused(format!(
                "the group names `{slug}` twice."
            )));
        }
    }
    Ok(())
}

fn find_trigger(triggers: &Triggers, id_or_slug: &str) -> Option<TriggerConfig> {
    let configs = triggers.read().unwrap_or_else(|e| e.into_inner());
    configs
        .get(id_or_slug)
        .or_else(|| configs.values().find(|c| c.slug == id_or_slug))
        .cloned()
}

fn build_trigger_grant(
    triggers: &Triggers,
    trigger: &str,
    side_effects: &[String],
    coding_agents: bool,
) -> Result<BatchItem, BatchError> {
    if !side_effects.is_empty() {
        return Err(BatchError::Refused(
            "category grants are retired. Use the trigger's program grant permission request."
                .into(),
        ));
    }
    let config = find_trigger(triggers, trigger.trim())
        .ok_or_else(|| BatchError::Refused(format!("no trigger \"{trigger}\" exists.")))?;
    let coding_agents = coding_agents && !config.coding_agent_grant;
    if !coding_agents {
        return Err(BatchError::Refused(format!(
            "that grants nothing the trigger \"{}\" lacks.",
            config.name
        )));
    }
    Ok(BatchItem::TriggerGrant {
        definition_digest: config.definition_digest(),
        trigger_id: config.id,
        side_effects: Vec::new(),
        coding_agents,
    })
}

enum AnyCard {
    Question(OpenCard),
    Tool(LegacyCard),
}

async fn any_open_cards(pool: &sqlx::PgPool, thread_id: Uuid) -> Result<Vec<AnyCard>, BatchError> {
    let questions = open_cards(pool, thread_id).await.map_err(unreadable)?;
    let tools = legacy::open_cards(pool, thread_id)
        .await
        .map_err(unreadable)?;
    Ok(questions
        .into_iter()
        .map(AnyCard::Question)
        .chain(tools.into_iter().map(AnyCard::Tool))
        .collect())
}

async fn build_card_answer(
    pool: &sqlx::PgPool,
    raiser: Uuid,
    thread_id: Uuid,
    tool_use_id: Option<&str>,
    option: &str,
) -> Result<BatchItem, BatchError> {
    if thread_id == raiser {
        return Err(BatchError::Refused(
            "that card is on this thread, and a thread never answers its own card.".into(),
        ));
    }
    let below = crate::core::store::is_thread_ancestor(pool, raiser, thread_id)
        .await
        .map_err(unreadable)?;
    if !below {
        return Err(BatchError::Refused(format!(
            "thread {thread_id} is not below this thread. A batch carries cards from its own \
             sub-threads only."
        )));
    }
    let mut cards = any_open_cards(pool, thread_id).await?;
    let card = match tool_use_id {
        Some(id) => cards
            .into_iter()
            .find(|card| match card {
                AnyCard::Question(c) => c.tool_use_id == id,
                AnyCard::Tool(c) => c.request_id == id,
            })
            .ok_or_else(|| {
                BatchError::Refused(format!("card {id} is not open on thread {thread_id}."))
            })?,
        None => match cards.len() {
            0 => {
                return Err(BatchError::Refused(format!(
                    "thread {thread_id} has no open card."
                )))
            }
            1 => cards.remove(0),
            n => {
                return Err(BatchError::Refused(format!(
                    "thread {thread_id} has {n} open cards, so name one with `tool_use_id`."
                )))
            }
        },
    };
    match card {
        AnyCard::Question(card) => answer_question_card(pool, thread_id, card, option).await,
        AnyCard::Tool(card) => answer_tool_card(card, option),
    }
}

fn option_labelled<'a, T>(
    options: &'a [T],
    label: impl Fn(&T) -> &str,
    wanted: &str,
) -> Result<&'a T, BatchError> {
    let wanted = wanted.trim();
    options
        .iter()
        .find(|o| label(o).trim().eq_ignore_ascii_case(wanted))
        .ok_or_else(|| {
            let labels: Vec<&str> = options.iter().map(&label).collect();
            BatchError::Refused(format!(
                "that card offers no option \"{wanted}\". It offers: {}.",
                labels.join(", ")
            ))
        })
}

async fn answer_question_card(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    card: OpenCard,
    option: &str,
) -> Result<BatchItem, BatchError> {
    let request = card.permission_request.as_ref();
    if request.is_some_and(|r| r.batch.is_some()) {
        return Err(BatchError::Refused(
            "that card is a batch, and no batch holds a batch.".into(),
        ));
    }
    if request.is_some_and(|r| r.action.needs_own_tap()) {
        return Err(BatchError::Refused(
            "that card shows details a batch line drops, so only a tap on the card itself \
             allows the act."
                .into(),
        ));
    }
    if card.multi_select {
        return Err(BatchError::Refused(
            "that card takes several picks, and a batch item picks exactly one option.".into(),
        ));
    }
    let picked = option_labelled(&card.options, |o| o.label.as_str(), option)?;
    if request.is_some_and(|r| {
        !r.choices
            .get(&picked.id)
            .is_some_and(|c| c.batch_may_pick())
    }) {
        return Err(BatchError::Refused(ALWAYS_ALLOW_REFUSAL.into()));
    }
    let approves = plan_approves(&HumanInput::Picked {
        label: Some(picked.label.clone()),
    });
    let plan = if approves {
        proposed_plan_binding(pool, thread_id)
            .await
            .map_err(BatchError::Refused)?
    } else {
        None
    };
    Ok(BatchItem::CardAnswer {
        thread_id,
        tool_use_id: card.tool_use_id,
        option_id: picked.id.clone(),
        option_label: picked.label.clone(),
        card_digest: card.digest,
        option_digest: picked.emits.as_ref().and_then(|event| event.digest.clone()),
        plan,
    })
}

fn answer_tool_card(card: LegacyCard, option: &str) -> Result<BatchItem, BatchError> {
    let options = card.options();
    let (pick, picked) = option_labelled(&options, |(_, o)| o.label.as_str(), option)?;
    if matches!(pick, LegacyPick::Narrow | LegacyPick::Broad) {
        return Err(BatchError::Refused(ALWAYS_ALLOW_REFUSAL.into()));
    }
    Ok(BatchItem::PermissionCardAnswer {
        thread_id: card.thread_id,
        lane: card.lane,
        request_id: card.request_id,
        pick: *pick,
        option_label: picked.label.clone(),
    })
}

fn excerpt(question: &str) -> String {
    let line = question.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= QUESTION_EXCERPT_CHARS {
        return line;
    }
    let cut: String = line.chars().take(QUESTION_EXCERPT_CHARS).collect();
    format!("{}…", cut.trim_end())
}

pub async fn word_batch(
    pool: &sqlx::PgPool,
    triggers: &Triggers,
    batch: &Batch,
) -> Result<String, BatchError> {
    let mut lines = Vec::with_capacity(batch.items.len());
    for (index, item) in batch.items.iter().enumerate() {
        let position = index + 1;
        let refused = |why: String| BatchError::Refused(format!("Item {position}: {why}"));
        let mut too_long = None;
        let text: ItemText = match item {
            BatchItem::CardAnswer {
                thread_id,
                tool_use_id,
                option_label,
                plan,
                ..
            } => word_card_answer(pool, *thread_id, tool_use_id, option_label, plan.as_ref())
                .await?
                .into(),
            BatchItem::PermissionCardAnswer {
                thread_id,
                lane,
                request_id,
                pick,
                option_label,
            } => {
                too_long = Some(
                    "that card shows too much text for a batch. Leave it to a tap on that card \
                     in its own thread."
                        .to_string(),
                );
                word_tool_card_answer(pool, *thread_id, *lane, request_id, *pick, option_label)
                    .await?
                    .ok_or_else(|| refused(format!("card {request_id} is no longer open.")))?
            }
            BatchItem::TriggerGrant {
                trigger_id,
                definition_digest,
                side_effects,
                coding_agents,
            } => {
                too_long = Some(
                    "that trigger's intent is too long for a batch. Ask the owner to turn on \
                     **Allow coding agents** in the trigger's settings instead."
                        .to_string(),
                );
                word_trigger_grant(
                    triggers,
                    trigger_id,
                    definition_digest,
                    side_effects,
                    *coding_agents,
                )
            }
            BatchItem::TriggerProgramGrant { pattern, .. } => {
                format!("Grant {pattern} and run the trigger again").into()
            }
            BatchItem::TriggerCommandGrant { covering, .. } if !covering.is_empty() => {
                format!("Grant {} and resume the run", covering.join(", ")).into()
            }
            BatchItem::TriggerCommandGrant { .. } => "Allow the command once and resume the run"
                .to_string()
                .into(),
            BatchItem::TriggerModelRetry { model, .. } => {
                format!("Try {model} again and resume the run").into()
            }
            BatchItem::TriggerFolderGrant { grant, .. } => {
                let folder = grant["folder"].as_str().unwrap_or("the requested folder");
                format!("Allow writes to {folder} and run the trigger again").into()
            }
            BatchItem::ReviewedTriggerProgramGrant { pattern, .. } => {
                format!("Grant {pattern} for future runs").into()
            }
            BatchItem::ReviewedTriggerProgramGrants { patterns, .. } => {
                format!("Grant {} for future runs", patterns.join(", ")).into()
            }
            BatchItem::WorkspaceClassification {
                workspaces,
                origin,
                evidence,
            } => word_classification(workspaces, *origin, evidence).into(),
            BatchItem::WorkspaceDeletion { workspaces } => {
                let names = workspaces
                    .iter()
                    .map(|slug| format!("`{slug}`"))
                    .collect::<Vec<_>>();
                format!(
                    "Move to Trash: {}. The broker keeps no database backup for a workspace it deletes.",
                    names.join(", ")
                ).into()
            }
        };
        let line = text.listed(position);
        if let Some(why) = too_long.filter(|_| line.chars().count() > MAX_ITEM_CHARS) {
            return Err(refused(format!(
                "{why} The limit is {MAX_ITEM_CHARS} characters."
            )));
        }
        lines.push(line);
    }
    let listed = lines.join("\n");
    let shown = listed.chars().count();
    if shown > MAX_BATCH_CHARS {
        return Err(BatchError::Refused(format!(
            "This batch shows {shown} characters, and a batch shows at most {MAX_BATCH_CHARS}. \
             Split it."
        )));
    }
    let all = |kind: fn(&BatchItem) -> bool| batch.items.iter().all(kind);
    let noun = if all(BatchItem::answers_a_card) {
        "answer"
    } else if all(|i| matches!(i, BatchItem::TriggerGrant { .. })) {
        "grant"
    } else {
        "item"
    };
    let lead = match batch.items.len() {
        1 => format!("Run this {noun} once?"),
        n => format!("Run these {n} {noun}s once?"),
    };
    Ok(PermissionCardText::new(&lead)
        .paragraph(
            "Lucidos checks each one again as it runs, and skips any whose card, plan, trigger \
             or workspace changed.",
        )
        .paragraph(&listed)
        .finish(None))
}

async fn thread_title(pool: &sqlx::PgPool, thread_id: Uuid) -> Result<String, BatchError> {
    let title: Option<(Option<String>, Option<String>)> =
        sqlx::query_as("SELECT title, first_message FROM thread_summaries WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_optional(pool)
            .await
            .map_err(unreadable)?;
    Ok(title
        .map(|(title, first)| crate::core::store::format_display_title(title, first))
        .map(|title| title.trim().to_string())
        .unwrap_or_else(|| "Untitled thread".to_owned()))
}

/// INVARIANT: What a permission request asks for, worded from its typed request and
/// never from the card's question, which quotes the agent's reason.
pub async fn word_permission_request(
    pool: &sqlx::PgPool,
    request: &PermissionRequest,
) -> Result<String, BatchError> {
    if request.action == Action::GrantDeviceSession {
        let (workspace, device, ttl) = request
            .breadth
            .as_deref()
            .and_then(crate::engine::permission::device_session::decode_target)
            .ok_or_else(|| BatchError::Refused("Invalid device session request".into()))?;
        return Ok(format!(
            "the permission request to grant device `{device}` a session in workspace \
             `{workspace}` for {ttl} seconds"
        ));
    }
    let Some(breadth) = request.breadth.as_deref() else {
        return Ok(format!(
            "the permission request for {}",
            request.action.act()
        ));
    };
    let target = match Uuid::parse_str(breadth) {
        Ok(thread_id) => format!("**{}**", thread_title(pool, thread_id).await?),
        Err(_) => format!("`{breadth}`"),
    };
    Ok(format!(
        "the permission request to {} {target}",
        request.action.word()
    ))
}

async fn word_card_answer(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    tool_use_id: &str,
    option_label: &str,
    plan: Option<&PlanBinding>,
) -> Result<String, BatchError> {
    let title = thread_title(pool, thread_id).await?;
    let card = open_cards(pool, thread_id)
        .await
        .map_err(unreadable)?
        .into_iter()
        .find(|c| c.tool_use_id == tool_use_id);
    let (asks, any_target) = match card {
        Some(OpenCard {
            permission_request: Some(request),
            options,
            ..
        }) => {
            let picked = options.iter().find(|o| o.label == option_label);
            let any_target = picked
                .and_then(|o| request.choices.get(&o.id))
                .is_some_and(|c| {
                    matches!(
                        c,
                        PermissionChoice::Grant {
                            breadth: GrantBreadth::Any,
                            ..
                        }
                    )
                });
            (word_permission_request(pool, &request).await?, any_target)
        }
        card => (
            format!(
                "\"{}\"",
                card.map(|c| excerpt(&c.question)).unwrap_or_default()
            ),
            false,
        ),
    };
    let mut line = format!("**{title}**: answer {asks} with **{option_label}**.");
    if any_target {
        line.push_str(" That allows it for any target, not only this one.");
    }
    if let Some(plan) = plan {
        line.push_str(&format!(
            " That approves the plan `{}` as committed now.",
            plan.plan_path
        ));
    }
    Ok(line)
}

async fn word_tool_card_answer(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    lane: LegacyLane,
    request_id: &str,
    pick: LegacyPick,
    option_label: &str,
) -> Result<Option<ItemText>, BatchError> {
    let Some(card) = legacy::open_cards(pool, thread_id)
        .await
        .map_err(unreadable)?
        .into_iter()
        .find(|c| c.lane == lane && c.request_id == request_id)
    else {
        return Ok(None);
    };
    let request: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM events WHERE aggregate_id = $1 AND event_type = $2 \
         AND payload->>'request_id' = $3 ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread_id.to_string())
    .bind(lane.requested_event())
    .bind(request_id)
    .fetch_one(pool)
    .await
    .map_err(unreadable)?;
    let title = thread_title(pool, thread_id).await?;
    Ok(Some(tool_card_text(
        &title,
        option_label,
        pick,
        &card,
        &request,
    )))
}

fn word_trigger_grant(
    triggers: &Triggers,
    trigger_id: &str,
    definition_digest: &str,
    side_effects: &[SideEffectCategory],
    coding_agents: bool,
) -> ItemText {
    let shown = &definition_digest[..definition_digest.len().min(SHOWN_DIGEST_CHARS)];
    let mut grants: Vec<&str> = Vec::new();
    if coding_agents {
        grants.push("Start coding agents");
    }
    grants.extend(side_effects.iter().map(SideEffectCategory::label));
    let grants = grants
        .iter()
        .map(|g| format!("**{g}**"))
        .collect::<Vec<_>>()
        .join(", ");
    let Some(config) = find_trigger(triggers, trigger_id) else {
        return format!("A trigger that no longer exists: grant {grants}.").into();
    };
    let (runs, intent) = match &config.run {
        TriggerRun::Intent { intent } => ("runs this intent".to_string(), intent.clone()),
        TriggerRun::Script { path } => (
            format!("runs the script {}", super::inline_code(path)),
            String::new(),
        ),
    };
    let servers = if config.mcp_servers.is_empty() {
        "It uses no MCP servers.".to_string()
    } else {
        format!("MCP servers: {}.", config.mcp_servers.join(", "))
    };
    ItemText::with_payload(
        format!(
            "Trigger **{}** (definition `{shown}`), which {runs}: grant {grants}. {servers}",
            config.name.trim()
        ),
        intent,
    )
}

/// INVARIANT: One line per group: the count, up to three slugs, the origin, and the
/// agent's evidence, quoted on one line so it cannot pose as engine text.
fn word_classification(workspaces: &[String], origin: ClassifiedOrigin, evidence: &str) -> String {
    let mut shown = workspaces
        .iter()
        .take(SHOWN_SLUGS)
        .map(|w| format!("`{w}`"))
        .collect::<Vec<_>>()
        .join(", ");
    if workspaces.len() > SHOWN_SLUGS {
        shown.push_str(&format!(" and {} more", workspaces.len() - SHOWN_SLUGS));
    }
    let count = match workspaces.len() {
        1 => "1 workspace".to_string(),
        n => format!("{n} workspaces"),
    };
    format!(
        "Classify **{count}** ({shown}) as **{}**, if still unclassified. The agent's \
         evidence: \u{201c}{}\u{201d}",
        origin.wire(),
        crate::engine::permission::one_line(evidence)
    )
}

pub async fn raise_batch(
    bus: &EventBus,
    triggers: &Triggers,
    raiser: Uuid,
    requests: &[BatchItemRequest],
) -> Result<String, BatchError> {
    let batch = build_batch(bus.pool(), triggers, raiser, requests).await?;
    let question = word_batch(bus.pool(), triggers, &batch).await?;
    let deletion_only = batch
        .items
        .iter()
        .all(|item| matches!(item, BatchItem::WorkspaceDeletion { .. }));
    let card = RequestCard {
        question,
        header: "Batch",
        action: Action::RunBatch,
        breadth: None,
        options: vec![
            RequestOption {
                label: if deletion_only {
                    super::menu::ALLOW_ONCE_LABEL
                } else {
                    RUN_LABEL
                }
                .into(),
                description:
                    "Run each item once, as listed. Lucidos reports items it cannot carry out."
                        .into(),
                choice: PermissionChoice::grant(
                    Lifetime::Once,
                    Holder::Thread { thread_id: raiser },
                ),
            },
            RequestOption {
                label: REFUSE_LABEL.into(),
                description: "Run nothing. Each card stays open in its own thread, and each \
                              trigger keeps the grants it has."
                    .into(),
                choice: PermissionChoice::Refuse,
            },
        ],
        batch: Some(batch),
    };
    prepare_request(bus, raiser, card)
        .await
        .map_err(|e| BatchError::Unreadable(format!("The batch could not be prepared: {e}")))
}

pub async fn item_drift(
    pool: &sqlx::PgPool,
    triggers: &Triggers,
    item: &BatchItem,
) -> Result<Option<String>, String> {
    item_drift_inner(pool, triggers, None, item).await
}

async fn item_drift_for_host(
    host: &dyn GuardHost,
    item: &BatchItem,
) -> Result<Option<String>, String> {
    item_drift_inner(host.pool(), host.trigger_configs(), Some(host), item).await
}

async fn item_drift_inner(
    pool: &sqlx::PgPool,
    triggers: &Triggers,
    host: Option<&dyn GuardHost>,
    item: &BatchItem,
) -> Result<Option<String>, String> {
    let card = match item {
        BatchItem::CardAnswer {
            thread_id,
            tool_use_id,
            option_id,
            option_label,
            card_digest,
            option_digest,
            plan,
        } => (
            thread_id,
            tool_use_id,
            option_id,
            option_label,
            card_digest,
            option_digest,
            plan,
        ),
        BatchItem::PermissionCardAnswer {
            thread_id,
            lane,
            request_id,
            pick,
            option_label,
        } => {
            let cards = legacy::open_cards(pool, *thread_id)
                .await
                .map_err(|e| format!("the card could not be read ({e})"))?;
            let Some(card) = cards
                .into_iter()
                .find(|c| c.lane == *lane && &c.request_id == request_id)
            else {
                return Ok(Some("the card is no longer open".into()));
            };
            let offered = card
                .options()
                .into_iter()
                .any(|(p, o)| p == *pick && &o.label == option_label);
            return Ok((!offered).then(|| "the card's options changed".into()));
        }
        BatchItem::TriggerGrant {
            trigger_id,
            definition_digest,
            ..
        }
        | BatchItem::TriggerProgramGrant {
            trigger_id,
            definition_digest,
            ..
        }
        | BatchItem::TriggerFolderGrant {
            trigger_id,
            definition_digest,
            ..
        }
        | BatchItem::TriggerCommandGrant {
            trigger_id,
            definition_digest,
            ..
        }
        | BatchItem::TriggerModelRetry {
            trigger_id,
            definition_digest,
            ..
        }
        | BatchItem::ReviewedTriggerProgramGrant {
            trigger_id,
            definition_digest,
            ..
        }
        | BatchItem::ReviewedTriggerProgramGrants {
            trigger_id,
            definition_digest,
            ..
        } => return Ok(trigger_drift(triggers, trigger_id, definition_digest)),
        BatchItem::WorkspaceClassification { workspaces, .. } => {
            return match host {
                Some(host) => host.unclassified_workspace_drift(workspaces).await,
                None => {
                    Err("guard host is required to check workspace classification drift".into())
                }
            };
        }
        BatchItem::WorkspaceDeletion { .. } => return Ok(None),
    };
    let (&thread_id, tool_use_id, option_id, option_label, card_digest, option_digest, plan) = card;

    let cards = open_cards(pool, thread_id)
        .await
        .map_err(|e| format!("the card could not be read ({e})"))?;
    let Some(card) = cards.into_iter().find(|c| &c.tool_use_id == tool_use_id) else {
        return Ok(Some("the card is no longer open".into()));
    };
    let Some(picked) = card
        .options
        .iter()
        .find(|option| &option.id == option_id && &option.label == option_label)
    else {
        return Ok(Some("the card's question or options changed".into()));
    };
    let current_digest = picked
        .emits
        .as_ref()
        .and_then(|event| event.digest.as_ref());
    if current_digest != option_digest.as_ref() {
        return Ok(Some("the picked option's digest has changed".into()));
    }
    if &card.digest != card_digest {
        return Ok(Some("the card's question or options changed".into()));
    }
    let Some(plan) = plan else {
        return Ok(None);
    };
    match proposed_plan_binding(pool, thread_id).await {
        Ok(Some(current)) if &current == plan => Ok(None),
        Ok(Some(current)) if current.marked_at != plan.marked_at => {
            Ok(Some("the plan was marked again".into()))
        }
        Ok(Some(_)) => Ok(Some("the plan's committed text changed".into())),
        Ok(None) => Ok(Some("the plan no longer waits for approval".into())),
        Err(why) => Ok(Some(why)),
    }
}

fn trigger_drift(triggers: &Triggers, trigger_id: &str, shown: &str) -> Option<String> {
    let configs = triggers.read().unwrap_or_else(|e| e.into_inner());
    match configs.get(trigger_id) {
        None => Some("the trigger no longer exists".into()),
        Some(config) if config.definition_digest() != shown => {
            Some("the trigger's definition changed".into())
        }
        Some(_) => None,
    }
}

pub async fn record_item(
    bus: &EventBus,
    raiser: Uuid,
    permission_id: Uuid,
    index: usize,
    item: &BatchItem,
    outcome: BatchItemOutcome,
) {
    let index = u32::try_from(index).unwrap_or(u32::MAX);
    if let Err(e) = bus
        .emit(BusEvent::Thread {
            thread_id: raiser,
            event: ThreadEvent::BatchItemRan {
                permission_id,
                index,
                item: item.clone(),
                outcome,
            },
            meta: EventMeta::NONE,
        })
        .await
    {
        crate::log_legacy!("[Batch] Receipt for item {index} of {permission_id} not recorded: {e}");
    }
}

fn trigger_registry_writer(host: &dyn GuardHost) -> TriggerRegistryWriter<'_> {
    TriggerRegistryWriter {
        event_bus: host.event_bus(),
        trigger_configs: host.trigger_configs(),
        write_lock: host.trigger_write_lock(),
        workspace_path: host.workspace_path(),
    }
}

/// INVARIANT: Spend a confirmed batch's grant once, then run each item that is still
/// exactly as the batch showed it. A lost spend runs nothing. A refused batch
/// ends the trigger runs that parked on it.
pub fn run_batch(
    host: Arc<dyn GuardHost>,
    raiser: Uuid,
    request: PermissionRequest,
    resolution: Resolution,
    actor: Option<MessageOrigin>,
) -> futures::future::BoxFuture<'static, ()> {
    Box::pin(async move {
        let Some(batch) = &request.batch else {
            return;
        };
        let permission_id = match resolution {
            Resolution::Granted(permission_id) => permission_id,
            Resolution::Refused => return refuse_blocked_runs(host.as_ref(), batch, actor).await,
            Resolution::RefusedStanding => {
                deny_blocked_entries(host.as_ref(), batch, actor.clone()).await;
                return refuse_blocked_runs(host.as_ref(), batch, actor).await;
            }
            _ => return,
        };
        let bus = host.event_bus();
        let permission = match super::permission_row(bus.pool(), permission_id).await {
            Ok(Some(permission)) => permission,
            Ok(None) => return,
            Err(e) => {
                crate::log_legacy!("[Batch] Grant {permission_id} on {raiser} unreadable: {e}");
                return;
            }
        };
        if !super::spend(bus, &permission).await {
            return;
        }
        let intact = items_digest(&batch.items).is_ok_and(|d| d == batch.digest);
        let mut widened_programs = false;
        for (index, item) in batch.items.iter().enumerate() {
            let drift = if intact {
                item_drift_for_host(host.as_ref(), item).await
            } else {
                Ok(Some(
                    "the batch's items no longer match what it showed".into(),
                ))
            };
            let outcome = match drift {
                Ok(None) => {
                    apply_item(host.as_ref(), raiser, item, &permission, actor.clone()).await
                }
                Ok(Some(reason)) | Err(reason) => BatchItemOutcome::Skipped { reason },
            };
            widened_programs |= permission.holder_kind == "trigger"
                && outcome == BatchItemOutcome::Applied
                && matches!(
                    item,
                    BatchItem::TriggerProgramGrant { .. } | BatchItem::TriggerCommandGrant { .. }
                );
            close_item(
                bus,
                Some(host.as_ref()),
                raiser,
                permission_id,
                index,
                item,
                outcome,
            )
            .await;
        }
        if widened_programs {
            resolve_cards_covered_by(host.as_ref(), raiser, permission_id, actor).await;
        }
    })
}

/// INVARIANT: A lasting trigger grant resolves the other waiting cards it covers.
/// The cited card is the one whose answer made this grant.
async fn resolve_cards_covered_by(
    host: &dyn GuardHost,
    raiser: Uuid,
    permission_id: Uuid,
    actor: Option<MessageOrigin>,
) {
    let card: Result<Option<String>, sqlx::Error> = sqlx::query_scalar(
        "SELECT payload->>'request_tool_use_id' FROM events \
          WHERE thread_id = $1 AND event_type = 'PermissionGranted' \
            AND payload->>'permission_id' = $2::text \
          LIMIT 1",
    )
    .bind(raiser)
    .bind(permission_id)
    .fetch_optional(host.pool())
    .await
    .map(Option::flatten);
    let card_id = match card {
        Ok(Some(card_id)) => card_id,
        Ok(None) => return,
        Err(error) => {
            crate::log_legacy!(
                "[Batch] The card behind grant {permission_id} is unreadable: {error}"
            );
            return;
        }
    };
    let by = crate::engine::thread_events::CoveringGrant {
        thread_id: raiser,
        card_id,
    };
    crate::engine::covered_gates::resolve_covered_gates(host, by, actor).await;
}

type ConfirmedBatchRow = (Uuid, Uuid, Option<String>, serde_json::Value, Vec<i64>);

const RESTARTED_REASON: &str = "Lucidos restarted before this item ran";

/// INVARIANT: Close out every batch a restart cut off. A confirmed batch runs after its
/// confirm returns, so a restart can stop it between items. Each item with no
/// receipt gets one, skipped, so the owner reads which cards still wait. A
/// confirm the restart caught before its spend is spent here, unrun. Runs at
/// boot, before any batch can run.
pub async fn close_cut_off_batches_on_startup(bus: &EventBus) {
    close_cut_off_batches_on_startup_inner(bus, None).await;
}

pub async fn close_cut_off_batches_on_startup_with_host(host: &dyn GuardHost) {
    close_cut_off_batches_on_startup_inner(host.event_bus(), Some(host)).await;
}

async fn close_cut_off_batches_on_startup_inner(bus: &EventBus, host: Option<&dyn GuardHost>) {
    let rows: Vec<ConfirmedBatchRow> = match sqlx::query_as(
        "SELECT p.permission_id, p.granted_in_thread_id, p.end_reason, \
                    q.payload->'permission_request'->'batch', \
                    ARRAY(SELECT (r.payload->>'index')::bigint FROM events r \
                           WHERE r.thread_id = p.granted_in_thread_id \
                             AND r.event_type = 'BatchItemRan' \
                             AND r.payload->>'permission_id' = p.permission_id::text) \
               FROM permissions p \
               JOIN events g ON g.thread_id = p.granted_in_thread_id \
                            AND g.event_type = 'PermissionGranted' \
                            AND g.payload->>'permission_id' = p.permission_id::text \
               JOIN events q ON q.thread_id = g.thread_id \
                            AND q.event_type = 'UserQuestionAsked' \
                            AND q.payload->>'tool_use_id' = g.payload->>'request_tool_use_id' \
              WHERE p.action = 'run-batch' \
                AND (p.ended_at IS NULL OR p.end_reason = 'spent')",
    )
    .fetch_all(bus.pool())
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            crate::log_legacy!("[Batch] Cut-off batches unreadable at boot: {e}");
            return;
        }
    };
    for (permission_id, raiser, end_reason, batch, ran) in rows {
        let Ok(batch) = serde_json::from_value::<Batch>(batch) else {
            continue;
        };
        if ran.len() >= batch.items.len() {
            continue;
        }
        if end_reason.is_none() {
            match super::permission_row(bus.pool(), permission_id).await {
                Ok(Some(permission)) if super::spend(bus, &permission).await => {}
                _ => continue,
            }
        }
        for (index, item) in batch.items.iter().enumerate() {
            if ran.contains(&i64::try_from(index).unwrap_or(i64::MAX)) {
                continue;
            }
            let outcome = BatchItemOutcome::Skipped {
                reason: RESTARTED_REASON.into(),
            };
            close_item(bus, host, raiser, permission_id, index, item, outcome).await;
        }
    }
}

fn outcome_of(result: Result<(), String>) -> BatchItemOutcome {
    match result {
        Ok(()) => BatchItemOutcome::Applied,
        Err(reason) => BatchItemOutcome::Skipped { reason },
    }
}

fn parked_run_thread(item: &BatchItem) -> Option<Uuid> {
    match item {
        BatchItem::TriggerProgramGrant {
            queue_entry_id: None,
            run_thread_id,
            ..
        }
        | BatchItem::TriggerFolderGrant {
            queue_entry_id: None,
            run_thread_id,
            ..
        }
        | BatchItem::TriggerCommandGrant { run_thread_id, .. }
        | BatchItem::TriggerModelRetry { run_thread_id, .. } => Some(*run_thread_id),
        _ => None,
    }
}

/// INVARIANT: Record one item's receipt. A parked run whose Allow was skipped can never
/// resume, so its turn ends as failed rather than waiting on an answered card.
async fn close_item(
    bus: &EventBus,
    host: Option<&dyn GuardHost>,
    raiser: Uuid,
    permission_id: Uuid,
    index: usize,
    item: &BatchItem,
    outcome: BatchItemOutcome,
) {
    let skipped = match (&outcome, parked_run_thread(item)) {
        (BatchItemOutcome::Skipped { reason }, Some(run)) => Some((run, reason.clone())),
        _ => None,
    };
    record_item(bus, raiser, permission_id, index, item, outcome).await;
    if let (Some((run, reason)), Some(host)) = (skipped, host) {
        host.fail_parked_run(run, &reason).await;
    }
}

async fn deny_blocked_entries(host: &dyn GuardHost, batch: &Batch, actor: Option<MessageOrigin>) {
    let writer = trigger_registry_writer(host);
    for item in &batch.items {
        let (trigger_id, programs, folders) = match item {
            BatchItem::TriggerProgramGrant {
                trigger_id,
                pattern,
                ..
            } => (trigger_id, vec![pattern.clone()], Vec::new()),
            BatchItem::TriggerCommandGrant {
                trigger_id,
                covering,
                ..
            } if covering.len() == 1 => (trigger_id, covering.clone(), Vec::new()),
            BatchItem::TriggerFolderGrant {
                trigger_id, grant, ..
            } => match serde_json::from_value::<crate::triggers::folder_grant::TriggerFolderGrant>(
                grant.clone(),
            ) {
                Ok(grant) => (trigger_id, Vec::new(), vec![grant.folder]),
                Err(e) => {
                    crate::log_legacy!("[Batch] The denied folder is unreadable: {e}");
                    continue;
                }
            },
            _ => continue,
        };
        match writer
            .deny(trigger_id, &programs, &folders, actor.clone())
            .await
        {
            Ok(true) => {}
            Ok(false) => crate::log_legacy!(
                "[Batch] The deny for trigger {trigger_id} was not saved: the trigger is gone or \
                 no owner's device answered"
            ),
            Err(e) => crate::log_legacy!("[Batch] The deny for trigger {trigger_id} failed: {e}"),
        }
    }
}

async fn refuse_blocked_runs(host: &dyn GuardHost, batch: &Batch, actor: Option<MessageOrigin>) {
    for run in batch.items.iter().filter_map(parked_run_thread) {
        lucidos_core::ports::scheduler::refuse_blocked_run_on_bus(
            host.event_bus(),
            host.pool(),
            run,
            actor.clone(),
        )
        .await;
    }
}

async fn apply_item(
    host: &dyn GuardHost,
    raiser: Uuid,
    item: &BatchItem,
    permission: &super::PermissionRow,
    actor: Option<MessageOrigin>,
) -> BatchItemOutcome {
    let permission_id = permission.permission_id;
    let lasting = permission.holder_kind == "trigger";
    let (thread_id, tool_use_id, option_id) = match item {
        BatchItem::CardAnswer {
            thread_id,
            tool_use_id,
            option_id,
            ..
        } => (*thread_id, tool_use_id, option_id),
        BatchItem::PermissionCardAnswer {
            lane,
            request_id,
            pick,
            ..
        } => {
            let answered_by = legacy::AnsweredBy {
                actor,
                picked_by: super::PickedBy::Batch { permission_id },
            };
            let resolved = legacy::resolve_pick(
                host,
                *lane,
                request_id.clone(),
                *pick,
                answered_by,
                "[Batch]",
            )
            .await;
            return if resolved {
                BatchItemOutcome::Applied
            } else {
                BatchItemOutcome::Skipped {
                    reason: "the card is no longer open".into(),
                }
            };
        }
        BatchItem::TriggerProgramGrant {
            trigger_id,
            definition_digest,
            pattern,
            queue_entry_id,
            run_thread_id,
        } => {
            let allow = BlockedRunAllow {
                trigger_id,
                definition_digest,
                scope: TriggerGrantScope::Program(pattern),
                queue_entry_id: *queue_entry_id,
                run_thread_id: *run_thread_id,
                lasting,
            };
            return outcome_of(host.allow_blocked_run(allow, actor).await);
        }
        BatchItem::TriggerCommandGrant {
            trigger_id,
            definition_digest,
            covering,
            run_thread_id,
            ..
        } => {
            let allow = BlockedRunAllow {
                trigger_id,
                definition_digest,
                scope: TriggerGrantScope::Command { covering },
                queue_entry_id: None,
                run_thread_id: *run_thread_id,
                lasting,
            };
            return outcome_of(host.allow_blocked_run(allow, actor).await);
        }
        BatchItem::TriggerModelRetry {
            trigger_id,
            definition_digest,
            switch_to,
            run_thread_id,
            ..
        } => {
            let allow = BlockedRunAllow {
                trigger_id,
                definition_digest,
                scope: TriggerGrantScope::Model {
                    switch_to: switch_to.as_ref(),
                },
                queue_entry_id: None,
                run_thread_id: *run_thread_id,
                lasting,
            };
            return outcome_of(host.allow_blocked_run(allow, actor).await);
        }
        BatchItem::TriggerFolderGrant {
            trigger_id,
            definition_digest,
            grant,
            queue_entry_id,
            run_thread_id,
        } => {
            let Ok(grant) = serde_json::from_value(grant.clone()) else {
                return BatchItemOutcome::Skipped {
                    reason: "The folder grant could not be read".into(),
                };
            };
            let allow = BlockedRunAllow {
                trigger_id,
                definition_digest,
                scope: TriggerGrantScope::Folder(&grant),
                queue_entry_id: *queue_entry_id,
                run_thread_id: *run_thread_id,
                lasting,
            };
            return outcome_of(host.allow_blocked_run(allow, actor).await);
        }
        BatchItem::ReviewedTriggerProgramGrant { .. }
        | BatchItem::ReviewedTriggerProgramGrants { .. } => {
            return BatchItemOutcome::Skipped {
                reason: "This review must be answered on its own card".into(),
            };
        }
        BatchItem::TriggerGrant { .. } => {
            return apply_trigger_grant(&trigger_registry_writer(host), item, actor).await
        }
        BatchItem::WorkspaceClassification {
            workspaces, origin, ..
        } => {
            return match host.classify_workspaces(workspaces, *origin).await {
                Ok(()) => BatchItemOutcome::Applied,
                Err(stop) if stop.moved == 0 => BatchItemOutcome::Skipped {
                    reason: stop.reason,
                },
                Err(stop) => BatchItemOutcome::PartlyApplied {
                    reason: stop.reason,
                },
            }
        }
        BatchItem::WorkspaceDeletion { workspaces } => {
            return host.delete_workspaces(workspaces, raiser).await;
        }
    };
    match host
        .answer_pending_question_picked_by(
            thread_id,
            tool_use_id.clone(),
            AnswerKind::Selected {
                option_id: option_id.clone(),
            },
            actor,
            None,
            PickedBy::Batch { permission_id },
        )
        .await
    {
        GuardAnswerResult::Resumed => BatchItemOutcome::Applied,
        GuardAnswerResult::Conflict(reason) => BatchItemOutcome::Skipped { reason },
    }
}

/// INVARIANT: Widen a trigger's grants by `item`. Under the registry's write lock, the
/// trigger must still have the digest the batch showed and the grants it held
/// a moment ago.
pub async fn apply_trigger_grant(
    writer: &TriggerRegistryWriter<'_>,
    item: &BatchItem,
    actor: Option<MessageOrigin>,
) -> BatchItemOutcome {
    let BatchItem::TriggerGrant {
        trigger_id,
        definition_digest,
        side_effects,
        coding_agents,
    } = item
    else {
        return BatchItemOutcome::Skipped {
            reason: "the item is not a trigger grant".into(),
        };
    };
    if !side_effects.is_empty() {
        return BatchItemOutcome::Skipped {
            reason: "category grants are retired".into(),
        };
    }
    let held = writer
        .trigger_configs
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(trigger_id)
        .map(|c| c.coding_agent_grant);
    let Some(held_coding_agents) = held else {
        return BatchItemOutcome::Skipped {
            reason: "the trigger no longer exists".into(),
        };
    };
    let payload = serde_json::json!({
        "trigger_id": trigger_id,
        "coding_agent_grant": held_coding_agents || *coding_agents,
    });
    let unchanged = |current: Option<&TriggerConfig>, _: &serde_json::Value| {
        current.is_some_and(|c| {
            c.definition_digest() == *definition_digest
                && c.coding_agent_grant == held_coding_agents
        })
    };
    match writer
        .write_if(TriggerWrite::Updated, trigger_id, payload, actor, unchanged)
        .await
    {
        Ok(true) => BatchItemOutcome::Applied,
        Ok(false) => BatchItemOutcome::Skipped {
            reason: "the trigger changed while the batch ran".into(),
        },
        Err(e) => BatchItemOutcome::Skipped {
            reason: format!("the grant could not be recorded ({e})"),
        },
    }
}
