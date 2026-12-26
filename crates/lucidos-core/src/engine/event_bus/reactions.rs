use super::*;
use crate::engine::thread_events::input_order::InputAdmission;
use crate::gateway_users::{self, UserSnapshot};
use lucidos_events::engine::thread_events::{
    queue::{ThreadQueueRequest, UserAddressing},
    valid_reaction, ActorMode, AgentParticipant, MessageOrigin, ReactionSide, ReactionTarget,
    Reactor,
};
use lucidos_store::core::store::reactions::{human, ReactionGroup, Reactions};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Deserialize, Serialize)]
pub struct ReactionAdd {
    pub emoji: String,
    pub request_id: String,
    pub target: Option<ReactionTarget>,
}

#[derive(Debug, Clone, Copy)]
pub enum Refusal {
    Forbidden,
    NotFound,
    Conflict,
    Invalid(&'static str),
}
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Forbidden => "You can only change your own reactions in this thread.",
            Self::NotFound => "That message or reply does not exist.",
            Self::Conflict => "That reaction request id already names a different reaction.",
            Self::Invalid(reason) => reason,
        })
    }
}
impl std::error::Error for Refusal {}

fn reactor(users: &UserSnapshot, thread: Uuid, actor: &MessageOrigin) -> Result<Reactor, Refusal> {
    match actor {
        MessageOrigin::Device { device_id } => Ok(human(users, device_id)),
        MessageOrigin::Api {
            mode: ActorMode::Agent,
            source_thread_id: Some(id),
            ..
        }
        | MessageOrigin::ThreadLink {
            mode: ActorMode::Agent,
            thread_id: id,
            ..
        } if *id == thread => Ok(Reactor::Agent { thread_id: thread }),
        _ => Err(Refusal::Forbidden),
    }
}

#[derive(sqlx::FromRow)]
pub struct ReactionTurn {
    pub reacted: bool,
    pub requested: bool,
}

enum Action {
    Add(ReactionAdd),
    Remove(Vec<Uuid>),
}
pub(super) struct Change {
    actor: MessageOrigin,
    action: Action,
    result: Option<Uuid>,
}
pub(super) struct Prepared<'a> {
    pub event: (ThreadEvent, EventMeta),
    pub wake: Option<(SystemEvent, AcceptedInputRegistration<'a>)>,
}

impl EventBus {
    pub async fn reactions(
        &self,
        thread: Uuid,
        actor: &MessageOrigin,
    ) -> Result<Vec<ReactionGroup>, Error> {
        let users = gateway_users::current();
        let viewer = reactor(&users, thread, actor)?;
        Ok(
            Reactions::load(&mut *self.pool().acquire().await?, thread, &users)
                .await?
                .groups(&viewer),
        )
    }

    pub async fn current_reaction_target(
        &self,
        thread: Uuid,
        actor: &MessageOrigin,
    ) -> Result<Option<ReactionTarget>, Error> {
        let viewer = reactor(&gateway_users::current(), thread, actor)?;
        if matches!(viewer, Reactor::Human { .. }) {
            return Ok(None);
        }
        let transcript = Transcript::load(&mut *self.pool().acquire().await?, thread).await?;
        match transcript.resolve(&viewer, None) {
            Ok(target) => Ok(Some(target)),
            Err(Refusal::NotFound | Refusal::Invalid(_)) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn reaction_turn(
        &self,
        thread: Uuid,
        chat_origin: Option<Uuid>,
    ) -> Result<ReactionTurn, sqlx::Error> {
        sqlx::query_as("SELECT
            count(*) FILTER (WHERE event_type IN ('ReactionAdded','ReactionJoined') AND payload->'actor'->>'kind'='agent') > 0 AS reacted,
            count(*) FILTER (WHERE event_type='ThreadReadRequested' AND NOT COALESCE((payload->>'parent_report')::boolean,false)) > 0 AS requested
            FROM events WHERE thread_id=$1 AND event_type IN ('ReactionAdded','ReactionJoined','ThreadReadRequested')
            AND sequence > CASE WHEN $2::uuid IS NOT NULL THEN
                (SELECT sequence FROM events WHERE id=$2 AND thread_id=$1)
            ELSE COALESCE((SELECT MAX(sequence) FROM events WHERE thread_id=$1
                AND event_type='CodingAgentIdled'),-1) END")
            .bind(thread).bind(chat_origin).fetch_one(self.pool()).await
    }

    pub async fn add_reaction(
        &self,
        thread: Uuid,
        actor: MessageOrigin,
        add: ReactionAdd,
    ) -> Result<Uuid, Error> {
        if !valid_reaction(&add.emoji) {
            return Err(Refusal::Invalid("A reaction must be exactly one emoji.").into());
        }
        if add.request_id.trim().is_empty() || add.request_id.len() > 256 {
            return Err(
                Refusal::Invalid("Provide a reaction request id of 1 to 256 bytes.").into(),
            );
        }
        let mut change = Change {
            actor,
            action: Action::Add(add),
            result: None,
        };
        self.change_reaction(thread, &mut change).await?;
        change
            .result
            .ok_or_else(|| "reaction was not recorded".into())
    }

    pub async fn remove_reactions(
        &self,
        thread: Uuid,
        actor: MessageOrigin,
        ids: Vec<Uuid>,
    ) -> Result<(), Error> {
        self.change_reaction(
            thread,
            &mut Change {
                actor,
                action: Action::Remove(ids),
                result: None,
            },
        )
        .await
    }

    async fn change_reaction(&self, thread: Uuid, change: &mut Change) -> Result<(), Error> {
        self.append_thread_events_with_question(
            thread,
            vec![],
            thread_emit_depth(thread),
            current_trigger_id(),
            None,
            Some(ThreadAppendEffect::Reaction(change)),
        )
        .await?
        .ok_or("reaction append refused")?;
        Ok(())
    }
}

impl Change {
    pub(super) async fn prepare<'a>(
        &mut self,
        bus: &'a EventBus,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        thread: Uuid,
    ) -> Result<Option<Prepared<'a>>, Error> {
        let users = gateway_users::current();
        let reactor = reactor(&users, thread, &self.actor)?;
        let meta = match reactor {
            Reactor::Human { .. } => EventMeta::with_actor(Some(self.actor.clone())),
            Reactor::Agent { .. } => EventMeta::NONE.authored_by(AgentParticipant::LucidosAgent),
        };
        let history = Reactions::load(tx, thread, &users).await?;
        let groups = history.groups(&reactor);
        let add = match &self.action {
            Action::Add(add) => add,
            Action::Remove(ids) => {
                let observed: HashSet<_> = ids.iter().copied().collect();
                let mut reaction_event_ids = vec![];
                for group in groups {
                    for id in group.reaction_event_ids {
                        if observed.contains(&id) {
                            if !group.mine {
                                return Err(Refusal::Forbidden.into());
                            }
                            reaction_event_ids.push(id);
                        }
                    }
                }
                if reaction_event_ids.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(Prepared {
                    event: (ThreadEvent::ReactionRemoved { reaction_event_ids }, meta),
                    wake: None,
                }));
            }
        };
        if let Some(old) = history.retry(&reactor, &add.request_id) {
            if old.emoji != add.emoji || add.target.is_some_and(|t| t != old.target) {
                return Err(Refusal::Conflict.into());
            }
            self.result = Some(old.id);
            return Ok(None);
        }
        let transcript = Transcript::load(tx, thread).await?;
        let target = transcript.resolve(&reactor, add.target)?;
        let request_id = add.request_id.clone();
        if let Some(group) = groups
            .iter()
            .find(|g| g.mine && g.target == target && g.emoji == add.emoji)
        {
            let reaction_event_id = group.reaction_event_ids[0];
            self.result = Some(reaction_event_id);
            return Ok(Some(Prepared {
                event: (
                    ThreadEvent::ReactionJoined {
                        reaction_event_id,
                        request_id,
                    },
                    meta,
                ),
                wake: None,
            }));
        }
        let id = Uuid::new_v4();
        self.result = Some(id);
        let mut wake = None;
        if let Reactor::Human { device_id, .. } = &reactor {
            if target.side == ReactionSide::Reply && transcript.latest == Some(target.turn_event_id)
            {
                let (open, coding):(bool,bool) = sqlx::query_as("SELECT open_cards <> '[]'::jsonb, is_coding_agent FROM thread_summaries WHERE thread_id=$1").bind(thread).fetch_one(&mut **tx).await?;
                if !open {
                    let message = context::summary(
                        &add.emoji,
                        target.side,
                        &transcript.replies[&target.turn_event_id],
                    );
                    let message_id = wake_message_id(id);
                    ordinary_submission::lock_ordinary_message(tx, message_id).await?;
                    let InputAdmission::Admitted(turn) = bus
                        .input_order
                        .admit_in_transaction(tx, thread, None, Some(message_id))
                        .await?
                    else {
                        return Err("reaction overtaken".into());
                    };
                    let request = ThreadQueueRequest::AgentChat {
                        message,
                        hook_args: Default::default(),
                        user_addressing: Some(Box::new(UserAddressing {
                            mentions: vec![],
                            agent_mentioned: true,
                        })),
                        thread_id: thread,
                        depth: 0,
                        event_id: Some(message_id.to_string()),
                        image_hashes: vec![],
                        device_id: Some(device_id.clone()),
                        app_context: None,
                        file_context: None,
                        url_context: None,
                        conflict_change_id: None,
                        model: None,
                        reasoning_effort: None,
                        provider: None,
                        use_coding_agent: Some(coding),
                        repo_id: None,
                        cc_model: None,
                        coding_agent: None,
                        title: None,
                        mode: ActorMode::Human,
                        origin: Some(self.actor.clone()),
                        parent_thread_id: None,
                        spawning_event_id: None,
                        wake_mode: None,
                        app_id: None,
                        integrated: false,
                        review: None,
                        spawning_trigger_id: None,
                    };
                    let intent = OrdinarySubmissionIntent::new(
                        thread,
                        message_id,
                        &json!({"kind":"reaction-wake","reaction_event_id":id}),
                    )?;
                    let receipt = SystemEvent::OrdinarySubmissionAccepted {
                        thread_id: thread,
                        message_event_id: message_id,
                        entry_id: id,
                        request: Box::new(request),
                        intent: Box::new(intent),
                        compose: None,
                        actor: Some(self.actor.clone()),
                    };
                    wake = Some((
                        receipt,
                        bus.register_accepted_input_turn(
                            id,
                            thread,
                            message_id,
                            turn,
                            &bus.input_order,
                        ),
                    ));
                }
            }
        }
        Ok(Some(Prepared {
            event: (
                ThreadEvent::ReactionAdded {
                    target,
                    emoji: add.emoji.clone(),
                    reactor,
                    wakes: wake.is_some(),
                    request_id,
                },
                EventMeta {
                    event_id: Some(id),
                    ..meta
                },
            ),
            wake,
        }))
    }
}

mod context;
mod delivery;
pub(super) use delivery::Delivery;

pub fn wake_message_id(reaction: Uuid) -> Uuid {
    Uuid::new_v5(&reaction, b"reaction-wake")
}

#[derive(Default)]
struct Transcript {
    messages: HashSet<Uuid>,
    replies: HashMap<Uuid, String>,
    latest: Option<Uuid>,
    consumed: Option<Uuid>,
    woken: bool,
}

impl Transcript {
    async fn load(tx: &mut sqlx::PgConnection, thread: Uuid) -> Result<Self, Error> {
        let rows = sqlx::query_as::<_, lucidos_store::core::store::ThreadEventRow>(
            "SELECT id AS event_id,event_type,sequence,created,payload FROM events
             WHERE thread_id=$1 AND event_type IN (
                'MessageReceived','CodingAgentUserMessageSent','UserOnlyMessagePosted',
                'ChatTurnSettingsResolved','CodingAgentInputRead','PromptInjected',
                'QueuedMessageRemoved','ResponseGenerated','TextStreamed','CodingAgentTextStreamed',
                'ResponseFailed','ResponseCanceled','ResponseAborted','ContinuationRequested',
                'ChildThreadCompleted','UserQuestionAnswered','TriggerStarted') ORDER BY sequence",
        )
        .bind(thread)
        .fetch_all(tx)
        .await?;
        Ok(Self::replay(&rows))
    }

    fn replay(rows: &[lucidos_store::core::store::ThreadEventRow]) -> Self {
        let mut view = Self::default();
        let mut current = None;
        let mut wakes = HashSet::new();
        let mut starters = HashSet::new();
        for row in rows {
            let id = row.event_id;
            let p = &row.payload;
            let link = |key: &str| p[key].as_str().and_then(|s| Uuid::parse_str(s).ok());
            let req = link("request_event_id");
            match row.event_type.as_str() {
                "MessageReceived" | "CodingAgentUserMessageSent" | "UserOnlyMessagePosted" => {
                    if link("reaction_event_id").is_some() {
                        wakes.insert(id);
                    } else if p["mode"].as_str().unwrap_or("human") == "human" {
                        view.messages.insert(id);
                    }
                    if row.event_type != "UserOnlyMessagePosted" {
                        starters.insert(id);
                        if current.is_none() && p["queued_for_permission"] != true {
                            current = Some(id);
                            view.consumed = Some(id);
                            view.woken = wakes.contains(&id);
                        }
                    }
                }
                "QueuedMessageRemoved" => {
                    if let Some(removed) = link("removed_message_id") {
                        view.messages.remove(&removed);
                    }
                }
                "ChatTurnSettingsResolved"
                | "TriggerStarted"
                | "ContinuationRequested"
                | "ChildThreadCompleted"
                | "UserQuestionAnswered" => {
                    let start = link("input_event_id").or(req).unwrap_or(id);
                    starters.insert(start);
                    current = Some(start);
                    view.consumed = Some(start);
                    view.woken = wakes.contains(&start);
                }
                "CodingAgentInputRead" | "PromptInjected" => {
                    if let Some(input) =
                        link("input_event_id").or_else(|| link("injected_message_id"))
                    {
                        if row.event_type == "CodingAgentInputRead" && starters.contains(&input) {
                            current = Some(input);
                            view.woken = wakes.contains(&input);
                        }
                        if view.messages.contains(&input) {
                            view.consumed = Some(input);
                        }
                    }
                }
                "TextStreamed" | "CodingAgentTextStreamed" | "ResponseGenerated" => {
                    let done = row.event_type == "ResponseGenerated";
                    if let Some(turn) = req.filter(|r| starters.contains(r)).or(current) {
                        let text = p["text"].as_str().unwrap_or_default();
                        if p["parent_tool_use_id"].is_null()
                            && p["progress_note"] != true
                            && !text.is_empty()
                        {
                            let reply = view.replies.entry(turn).or_default();
                            if done && !text.trim().is_empty() {
                                reply.clear();
                            }
                            reply.push_str(text);
                            if !reply.trim().is_empty() {
                                view.latest = Some(turn);
                            }
                        }
                    }
                    if done {
                        current = None;
                    }
                }
                "ResponseFailed" | "ResponseCanceled" | "ResponseAborted" => current = None,
                _ => {}
            }
        }
        view
    }

    fn resolve(
        &self,
        reactor: &Reactor,
        target: Option<ReactionTarget>,
    ) -> Result<ReactionTarget, Refusal> {
        let agent = matches!(reactor, Reactor::Agent { .. });
        if agent && self.woken {
            return Err(Refusal::Invalid(
                "A reaction started this turn. Answer in text instead.",
            ));
        }
        let target = match target {
            Some(t) => t,
            None if agent => ReactionTarget {
                turn_event_id: self.consumed.ok_or(Refusal::NotFound)?,
                side: ReactionSide::Message,
            },
            None => return Err(Refusal::Invalid("Choose a message or reply to react to.")),
        };
        match target.side {
            ReactionSide::Message if self.messages.contains(&target.turn_event_id) => Ok(target),
            ReactionSide::Reply
                if self
                    .replies
                    .get(&target.turn_event_id)
                    .is_some_and(|text| !text.trim().is_empty()) =>
            {
                Ok(target)
            }
            _ => Err(Refusal::NotFound),
        }
    }
}

#[cfg(test)]
#[path = "reactions_tests.rs"]
mod tests;
