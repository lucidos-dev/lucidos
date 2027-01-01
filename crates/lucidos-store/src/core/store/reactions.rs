use crate::engine::thread_events::{ReactionTarget, Reactor, ThreadEvent};
use crate::gateway_users::UserSnapshot;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

type Error = Box<dyn std::error::Error + Send + Sync>;

pub fn human(users: &UserSnapshot, device: &str) -> Reactor {
    Reactor::Human {
        device_id: device.into(),
        user_id: users.user_of_device(device).map(|u| u.id),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Owner {
    User(String),
    Device(String),
    Agent(Uuid),
}

fn owner(users: &UserSnapshot, reactor: &Reactor) -> Owner {
    match reactor {
        Reactor::Agent { thread_id } => Owner::Agent(*thread_id),
        Reactor::Human {
            user_id: Some(id), ..
        } => Owner::User(users.canonical_user_id(id).into()),
        Reactor::Human {
            device_id,
            user_id: None,
        } => users
            .user_of_device(device_id)
            .map_or_else(|| Owner::Device(device_id.clone()), |u| Owner::User(u.id)),
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ReactionGroup {
    pub reaction_event_ids: Vec<Uuid>,
    pub target: ReactionTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_event_id: Option<Uuid>,
    pub emoji: String,
    /// Equal for groups by one person, and meaningless outside this response.
    pub reactor: usize,
    pub label: String,
    pub mine: bool,
    pub created: DateTime<Utc>,
}

pub struct Addition {
    pub id: Uuid,
    pub target: ReactionTarget,
    pub reply_event_id: Option<Uuid>,
    pub emoji: String,
    pub wakes: bool,
    owner: Owner,
    created: DateTime<Utc>,
}

pub struct Reactions<'a> {
    users: &'a UserSnapshot,
    additions: Vec<Addition>,
    by_id: HashMap<Uuid, usize>,
    requests: HashMap<(Owner, String), usize>,
    removed: HashSet<Uuid>,
}

impl<'a> Reactions<'a> {
    fn new(users: &'a UserSnapshot) -> Self {
        Self {
            users,
            additions: vec![],
            by_id: HashMap::new(),
            requests: HashMap::new(),
            removed: HashSet::new(),
        }
    }

    pub async fn load(
        conn: &mut sqlx::PgConnection,
        thread: Uuid,
        users: &'a UserSnapshot,
    ) -> Result<Self, Error> {
        let mut history = Self::new(users);
        let rows = sqlx::query_as::<_, super::ThreadEventRow>(
            "SELECT id AS event_id, sequence, created, event_type, payload FROM events
             WHERE thread_id = $1 AND event_type IN ('ReactionAdded','ReactionJoined','ReactionRemoved') ORDER BY sequence"
        ).bind(thread).fetch_all(conn).await?;
        for row in rows {
            history.apply(
                row.event_id,
                row.created,
                ThreadEvent::from_stored(&row.event_type, row.payload)?,
            )?;
        }
        Ok(history)
    }

    fn apply(&mut self, id: Uuid, created: DateTime<Utc>, event: ThreadEvent) -> Result<(), Error> {
        match event {
            ThreadEvent::ReactionAdded {
                target,
                emoji,
                reactor,
                wakes,
                request_id,
                reply_event_id,
            } => {
                let index = self.additions.len();
                let owner = owner(self.users, &reactor);
                self.by_id.insert(id, index);
                self.requests.insert((owner.clone(), request_id), index);
                self.additions.push(Addition {
                    id,
                    target,
                    reply_event_id,
                    emoji,
                    owner,
                    wakes,
                    created,
                });
            }
            ThreadEvent::ReactionJoined {
                reaction_event_id,
                request_id,
            } => {
                let index = *self
                    .by_id
                    .get(&reaction_event_id)
                    .ok_or("missing joined reaction")?;
                self.requests
                    .insert((self.additions[index].owner.clone(), request_id), index);
            }
            ThreadEvent::ReactionRemoved { reaction_event_ids } => {
                self.removed.extend(reaction_event_ids)
            }
            _ => return Err("unexpected reaction history event".into()),
        }
        Ok(())
    }

    pub fn retry(&self, reactor: &Reactor, key: &str) -> Option<&Addition> {
        self.requests
            .get(&(owner(self.users, reactor), key.into()))
            .map(|i| &self.additions[*i])
    }

    fn active(&self) -> impl Iterator<Item = &Addition> {
        self.additions
            .iter()
            .filter(|a| !self.removed.contains(&a.id))
    }

    pub fn groups(&self, viewer: &Reactor) -> Vec<ReactionGroup> {
        let viewer = owner(self.users, viewer);
        let mut groups = Vec::<ReactionGroup>::new();
        let mut positions = HashMap::new();
        let mut reactors = HashMap::new();
        for a in self.active() {
            let next = reactors.len();
            let reactor = *reactors.entry(&a.owner).or_insert(next);
            let index = positions
                .entry((&a.owner, a.target, a.reply_event_id, &a.emoji))
                .or_insert_with(|| {
                    let label = match &a.owner {
                        Owner::Agent(_) => "Agent".into(),
                        Owner::Device(_) => "Device".into(),
                        Owner::User(id) => self
                            .users
                            .user_of_id(id)
                            .map_or_else(|| "User".into(), |u| u.name),
                    };
                    groups.push(ReactionGroup {
                        reaction_event_ids: vec![],
                        target: a.target,
                        reply_event_id: a.reply_event_id,
                        emoji: a.emoji.clone(),
                        reactor,
                        label,
                        mine: a.owner == viewer,
                        created: a.created,
                    });
                    groups.len() - 1
                });
            groups[*index].reaction_event_ids.push(a.id);
        }
        groups
    }
}

/// INVARIANT: The frontend alone groups a turn into panels, so the turn event may be
/// any earlier event. It also accepts texts the app does not draw, such as an ordinary
/// completion. The app shows those under the turn's last message (`holds` in
/// `store/reactions.ts`).
pub async fn is_visible_reply(
    tx: &mut sqlx::PgConnection,
    thread: Uuid,
    turn: Uuid,
    reply: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        r"SELECT EXISTS(
            SELECT FROM events r JOIN events t ON t.thread_id=r.thread_id AND t.sequence < r.sequence
            WHERE r.thread_id=$1 AND t.id=$2 AND r.id=$3
              AND r.event_type IN ('TextStreamed','CodingAgentTextStreamed','ResponseGenerated')
              AND COALESCE(r.payload->>'parent_tool_use_id','')=''
              AND r.payload->>'text' ~ '\S')",
    )
    .bind(thread)
    .bind(turn)
    .bind(reply)
    .fetch_one(tx)
    .await
}

#[cfg(test)]
#[path = "reactions_tests.rs"]
mod tests;
