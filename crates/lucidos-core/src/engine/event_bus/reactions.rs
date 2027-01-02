use super::*;
use crate::gateway_users::{self, UserSnapshot};
use lucidos_events::engine::thread_events::{
    valid_reaction, ActorMode, AgentParticipant, MessageOrigin, ReactionSide, ReactionTarget,
    Reactor,
};
use lucidos_store::core::store::reactions::{human, is_visible_reply, ReactionGroup, Reactions};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Deserialize, Serialize)]
pub struct ReactionAdd {
    pub emoji: String,
    pub request_id: String,
    pub target: Option<ReactionTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_event_id: Option<Uuid>,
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
    pub wake: bool,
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
        let transcript = Transcript::load(&mut *self.pool().acquire().await?, thread, &[]).await?;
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
            count(*) FILTER (WHERE event_type='ThreadReadRequested' AND NOT COALESCE((payload->>'parent_report')::boolean,false)) > 0 AS requested,
            EXISTS (
                SELECT 1 FROM events
                WHERE thread_id=$1 AND event_type='MessageReceived' AND payload ? 'reaction_event_id'
                AND (($2::uuid IS NOT NULL AND id=$2) OR ($2::uuid IS NULL AND sequence > COALESCE((SELECT MAX(sequence) FROM events WHERE thread_id=$1 AND event_type='CodingAgentIdled'),-1)))
            ) AS wake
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
    pub(super) async fn prepare(
        &mut self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        thread: Uuid,
    ) -> Result<Option<(ThreadEvent, EventMeta)>, Error> {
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
                return Ok(Some((
                    ThreadEvent::ReactionRemoved { reaction_event_ids },
                    meta,
                )));
            }
        };
        let names = |reply| add.reply_event_id.is_none_or(|named| reply == Some(named));
        if let Some(old) = history.retry(&reactor, &add.request_id) {
            if old.emoji != add.emoji
                || add.target.is_some_and(|t| t != old.target)
                || !names(old.reply_event_id)
            {
                return Err(Refusal::Conflict.into());
            }
            self.result = Some(old.id);
            return Ok(None);
        }
        let targets: Vec<_> = add.target.iter().map(|t| t.turn_event_id).collect();
        let transcript = Transcript::load(tx, thread, &targets).await?;
        let target = match (add.target, add.reply_event_id) {
            (target, None) => transcript.resolve(&reactor, target)?,
            (Some(target), Some(reply)) if target.side == ReactionSide::Reply => {
                transcript.may_react(&reactor)?;
                if !is_visible_reply(tx, thread, target.turn_event_id, reply).await? {
                    return Err(Refusal::NotFound.into());
                }
                target
            }
            _ => {
                return Err(
                    Refusal::Invalid("Only a reaction to a reply can name its text.").into(),
                )
            }
        };
        let request_id = add.request_id.clone();
        if let Some(group) = groups.iter().find(|g| {
            g.mine && g.target == target && g.emoji == add.emoji && names(g.reply_event_id)
        }) {
            let reaction_event_id = group.reaction_event_ids[0];
            self.result = Some(reaction_event_id);
            return Ok(Some((
                ThreadEvent::ReactionJoined {
                    reaction_event_id,
                    request_id,
                },
                meta,
            )));
        }
        let id = Uuid::new_v4();
        self.result = Some(id);
        Ok(Some((
            ThreadEvent::ReactionAdded {
                target,
                emoji: add.emoji.clone(),
                reactor,
                wakes: false,
                request_id,
                reply_event_id: add.reply_event_id,
            },
            EventMeta {
                event_id: Some(id),
                ..meta
            },
        )))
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
    /// The reply text that follows each requested target, up to the next divider or
    /// the end of its turn. A divider inside a turn starts a reply that `replies`
    /// files under the turn.
    sections: HashMap<Uuid, String>,
    latest: Option<Uuid>,
    consumed: Option<Uuid>,
    woken: bool,
}

/// A coding agent's final event repeats its whole turn, joining the parts with new
/// whitespace. A chat's holds only the final answer.
fn repeats(whole: &str, part: &str) -> bool {
    let words = |text: &str| text.split_whitespace().collect::<String>();
    words(whole).contains(&words(part))
}

impl Transcript {
    async fn load(
        tx: &mut sqlx::PgConnection,
        thread: Uuid,
        targets: &[Uuid],
    ) -> Result<Self, Error> {
        let rows = sqlx::query_as::<_, lucidos_store::core::store::ThreadEventRow>(
            "SELECT id AS event_id,event_type,sequence,created,payload FROM events
             WHERE thread_id=$1 AND (id = ANY($2) OR event_type IN (
                'MessageReceived','CodingAgentUserMessageSent','UserOnlyMessagePosted',
                'ChatTurnSettingsResolved','CodingAgentInputRead','PromptInjected',
                'QueuedMessageRemoved','ResponseGenerated','TextStreamed','CodingAgentTextStreamed',
                'ResponseFailed','ResponseCanceled','ResponseAborted','ContinuationRequested',
                'ChildThreadCompleted','UserQuestionAnswered','TriggerStarted',
                'UserQuestionAsked','CodingAgentPermissionRequest','CommandPermissionRequested',
                'McpPermissionRequested','McpConsentRequested','ContinuationStarted','ChildReportTaken')) ORDER BY sequence",
        )
        .bind(thread)
        .bind(targets)
        .fetch_all(tx)
        .await?;
        Ok(Self::replay(&rows, targets))
    }

    fn replay(rows: &[lucidos_store::core::store::ThreadEventRow], targets: &[Uuid]) -> Self {
        let mut view = Self::default();
        let mut current = None;
        let mut wakes = HashSet::new();
        let mut starters = HashSet::new();
        let mut open = HashSet::new();
        let mut begun = HashSet::new();
        for row in rows {
            let id = row.event_id;
            let p = &row.payload;
            let link = |key: &str| p[key].as_str().and_then(|s| Uuid::parse_str(s).ok());
            let req = link("request_event_id");
            let kind = row.event_type.as_str();
            // A divider the app draws elsewhere may precede the text, so only a section
            // that already holds text ends here. A missing kind lengthens an excerpt.
            if matches!(
                kind,
                "PromptInjected"
                    | "CodingAgentInputRead"
                    | "UserQuestionAsked"
                    | "CodingAgentPermissionRequest"
                    | "CommandPermissionRequested"
                    | "McpPermissionRequested"
                    | "McpConsentRequested"
                    | "ContinuationStarted"
                    | "ChildThreadCompleted"
                    | "ChildReportTaken"
            ) {
                open.retain(|section| !view.sections.contains_key(section));
            }
            if targets.contains(&id) {
                open.insert(id);
            }
            // Text that streams while an input still waits belongs to the turn before it.
            if let Some(input) = link("input_event_id")
                .or_else(|| link("injected_message_id"))
                .or_else(|| req.filter(|_| kind == "ChatTurnSettingsResolved"))
                .filter(|input| targets.contains(input) && begun.insert(*input))
            {
                view.sections.remove(&input);
                open.insert(input);
            }
            match kind {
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
                        let drawn = p["parent_tool_use_id"].is_null() && !text.is_empty();
                        if drawn && p["progress_note"] != true {
                            let reply = view.replies.entry(turn).or_default();
                            if done && !text.trim().is_empty() {
                                reply.clear();
                            }
                            reply.push_str(text);
                            if !reply.trim().is_empty() {
                                view.latest = Some(turn);
                            }
                        }
                        if drawn {
                            for section in &open {
                                let reply = view.sections.entry(*section).or_default();
                                if done && !text.trim().is_empty() && !repeats(text, reply) {
                                    reply.clear();
                                }
                                if !done || reply.trim().is_empty() {
                                    reply.push_str(text);
                                }
                            }
                        }
                    }
                    if done {
                        current = None;
                        open.clear();
                    }
                }
                "ResponseFailed" | "ResponseCanceled" | "ResponseAborted" => {
                    current = None;
                    open.clear();
                }
                _ => {}
            }
        }
        view
    }

    fn may_react(&self, reactor: &Reactor) -> Result<(), Refusal> {
        if self.woken && matches!(reactor, Reactor::Agent { .. }) {
            return Err(Refusal::Invalid(
                "A reaction started this turn. Answer in text instead.",
            ));
        }
        Ok(())
    }

    fn reply(&self, target: Uuid) -> Option<&str> {
        [&self.sections, &self.replies]
            .into_iter()
            .filter_map(|texts| texts.get(&target).map(String::as_str))
            .find(|text| !text.trim().is_empty())
    }

    fn resolve(
        &self,
        reactor: &Reactor,
        target: Option<ReactionTarget>,
    ) -> Result<ReactionTarget, Refusal> {
        self.may_react(reactor)?;
        let agent = matches!(reactor, Reactor::Agent { .. });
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
            ReactionSide::Reply if self.reply(target.turn_event_id).is_some() => Ok(target),
            _ => Err(Refusal::NotFound),
        }
    }
}

#[cfg(test)]
#[path = "reactions_tests.rs"]
mod tests;
