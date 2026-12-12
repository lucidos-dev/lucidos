use uuid::Uuid;

pub use super::tool_grants::AnsweredBy;
use super::PermissionRequest;
use crate::engine::thread_events::{
    AllowScope, GrantOffer, OfferWithheld, QuestionOption, ThreadEvent,
    UNPROVEN_WORKSPACE_DESTRUCTION_NOTE,
};

pub use crate::engine::thread_events::permission::legacy::{LegacyLane, LegacyPick};

pub fn derive_mcp_allow_pattern(server_id: &str, tool: &str, scope: AllowScope) -> Option<String> {
    if server_id.is_empty() || tool.is_empty() {
        return None;
    }
    Some(match scope {
        AllowScope::Broad => format!("Mcp({server_id}:*)"),
        AllowScope::Narrow | AllowScope::Session => format!("Mcp({server_id}:{tool})"),
    })
}

pub fn mcp_offer(server_id: &str, tool_name: &str) -> GrantOffer {
    let pattern = |scope| derive_mcp_allow_pattern(server_id, tool_name, scope);
    GrantOffer {
        deny: None,
        broad: pattern(AllowScope::Broad),
        narrow: pattern(AllowScope::Narrow),
        session: pattern(AllowScope::Session),
        withheld: None,
    }
}

pub fn pick_words(pick: LegacyPick, offer: &GrantOffer) -> Option<(String, String)> {
    let line = pick.scope().and_then(|scope| offer.pattern(scope));
    match (pick, line) {
        (LegacyPick::Once, _) => Some(("Allow once".into(), "Just this one time.".into())),
        (LegacyPick::Deny, _) => Some((
            "Deny".into(),
            "Refuse it. Lucidos is told no and carries on.".into(),
        )),
        (LegacyPick::Session, Some(_)) => Some((
            "Allow for this thread".into(),
            "This and anything like it, for the rest of this conversation.".into(),
        )),
        (LegacyPick::Narrow | LegacyPick::Broad, Some(line)) => Some((
            format!("Always allow `{line}`"),
            "Every future session may do this without asking, until it is revoked.".into(),
        )),
        (LegacyPick::Session | LegacyPick::Narrow | LegacyPick::Broad, None) => None,
    }
}

pub fn offered_picks(offer: &GrantOffer) -> Vec<(LegacyPick, String, String)> {
    LegacyPick::ALL
        .into_iter()
        .filter_map(|pick| pick_words(pick, offer).map(|(label, detail)| (pick, label, detail)))
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct LegacyCard {
    pub lane: LegacyLane,
    pub thread_id: Uuid,
    pub request_id: String,
    pub sequence: i64,
    pub question: String,
    pub tool_name: String,
    pub offer: GrantOffer,
}

fn text(payload: &serde_json::Value, key: &str) -> Option<String> {
    let value = payload.get(key)?.as_str()?.trim();
    (!value.is_empty()).then(|| value.to_string())
}

impl LegacyCard {
    fn from_payload(
        lane: LegacyLane,
        thread_id: Uuid,
        sequence: i64,
        payload: &serde_json::Value,
    ) -> Option<Self> {
        if lane == LegacyLane::CodingAgent
            && payload
                .get("auto_resolved")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
        {
            return None;
        }
        let request_id = text(payload, "request_id")?;
        let tool_name = text(payload, "tool_name").unwrap_or_default();
        let summary = text(payload, "summary").unwrap_or_default();
        let (question, offer) = match lane {
            LegacyLane::Command => {
                let command = text(payload, "command").unwrap_or_default();
                let stamped = payload
                    .get("grant_offer")
                    .and_then(|offer| serde_json::from_value(offer.clone()).ok());
                (format!("{summary}\n{command}"), stamped.unwrap_or_default())
            }
            LegacyLane::Mcp => {
                let server_id = text(payload, "server_id").unwrap_or_default();
                let server_name = text(payload, "server_name").unwrap_or_else(|| server_id.clone());
                let arguments = text(payload, "arguments_summary").unwrap_or_default();
                (
                    format!("{server_name} wants to use its {tool_name} tool.\n{arguments}"),
                    mcp_offer(&server_id, &tool_name),
                )
            }
            LegacyLane::CodingAgent => (
                summary,
                payload
                    .get("grant_offer")
                    .and_then(|offer| serde_json::from_value(offer.clone()).ok())
                    .unwrap_or_default(),
            ),
        };
        let question = if offer
            .withheld
            .is_some_and(OfferWithheld::standing_deny_unavailable)
        {
            let note =
                "Couldn’t check Always deny rules. Review this command before allowing it once.";
            let secret_note =
                if offer.withheld == Some(OfferWithheld::StandingDenyUnavailableSecretRead) {
                    " This reads Lucidos’s private files."
                } else {
                    ""
                };
            format!("{note}{secret_note}\n{question}")
        } else if offer.withheld == Some(OfferWithheld::UnprovenWorkspaceDestruction) {
            format!("{UNPROVEN_WORKSPACE_DESTRUCTION_NOTE}\n{question}")
        } else {
            question
        };
        Some(Self {
            lane,
            thread_id,
            request_id,
            sequence,
            question: question.trim().to_string(),
            tool_name,
            offer,
        })
    }

    pub fn from_event(thread_id: Uuid, sequence: i64, event: &ThreadEvent) -> Option<Self> {
        let lane = match event {
            ThreadEvent::CommandPermissionRequested { .. } => LegacyLane::Command,
            ThreadEvent::CodingAgentPermissionRequest {
                auto_resolved: true,
                ..
            } => return None,
            ThreadEvent::CodingAgentPermissionRequest { .. } => LegacyLane::CodingAgent,
            ThreadEvent::McpPermissionRequested { .. } => LegacyLane::Mcp,
            _ => return None,
        };
        let payload = serde_json::to_value(event).ok()?;
        Self::from_payload(lane, thread_id, sequence, &payload)
    }

    pub fn options(&self) -> Vec<(LegacyPick, QuestionOption)> {
        offered_picks(&self.offer)
            .into_iter()
            .map(|(pick, label, detail)| {
                let option = QuestionOption {
                    id: pick.option_id(),
                    label,
                    description: Some(detail),
                    preview: None,
                    widget: None,
                    quiet: false,
                    quiet_reply: None,
                };
                (pick, option)
            })
            .collect()
    }

    pub fn pick_of(&self, option_id: &str) -> Option<LegacyPick> {
        self.options()
            .into_iter()
            .find(|(_, option)| option.id == option_id)
            .map(|(pick, _)| pick)
    }

    pub fn request(&self) -> PermissionRequest {
        PermissionRequest {
            action: self.lane.action(),
            breadth: (!self.tool_name.is_empty()).then(|| self.tool_name.clone()),
            prepared: None,
            choices: self
                .options()
                .into_iter()
                .map(|(pick, option)| (option.id, pick.choice(self.thread_id)))
                .collect(),
            batch: None,
            lines: None,
            holds_a_turn: false,
            wakes_thread: false,
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl LegacyCard {
    fn of(event: ThreadEvent) -> Self {
        Self::from_event(Uuid::nil(), 0, &event).expect("a tool-permission request")
    }

    pub fn command(request_id: &str, tool_name: &str, command: &str, summary: &str) -> Self {
        Self::of(ThreadEvent::CommandPermissionRequested {
            decision_trace: None,
            request_id: request_id.into(),
            tool_use_id: format!("toolu-{request_id}"),
            tool_name: tool_name.into(),
            command: command.into(),
            summary: summary.into(),
            grant_head: None,
            grant_offer: None,
        })
    }

    pub fn mcp(
        request_id: &str,
        server_id: &str,
        server_name: &str,
        tool_name: &str,
        arguments_summary: &str,
    ) -> Self {
        Self::of(ThreadEvent::McpPermissionRequested {
            request_id: request_id.into(),
            tool_use_id: format!("toolu-{request_id}"),
            server_id: server_id.into(),
            server_name: server_name.into(),
            tool_name: tool_name.into(),
            arguments_summary: arguments_summary.into(),
        })
    }

    pub fn coding_agent(request_id: &str, offer: Option<GrantOffer>, summary: &str) -> Self {
        Self::of(ThreadEvent::CodingAgentPermissionRequest {
            request_id: request_id.into(),
            tool_use_id: format!("toolu-{request_id}"),
            tool_name: "Bash".into(),
            input: serde_json::json!({}),
            summary: summary.into(),
            auto_resolved: false,
            grant_offer: offer,
        })
    }
}

pub async fn open_cards(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
) -> Result<Vec<LegacyCard>, sqlx::Error> {
    let mut cards = Vec::new();
    for lane in LegacyLane::ALL {
        let rows: Vec<(i64, serde_json::Value)> = sqlx::query_as(
            "SELECT q.sequence, q.payload FROM events q \
             WHERE q.thread_id = $1 AND q.event_type = $2 \
               AND NOT EXISTS ( \
                 SELECT 1 FROM events r \
                 WHERE r.thread_id = $1 AND r.event_type = $3 \
                   AND r.payload->>'request_id' = q.payload->>'request_id' )",
        )
        .bind(thread_id)
        .bind(lane.requested_event())
        .bind(lane.resolved_event())
        .fetch_all(pool)
        .await?;
        cards.extend(rows.iter().filter_map(|(sequence, payload)| {
            LegacyCard::from_payload(lane, thread_id, *sequence, payload)
        }));
    }
    cards.sort_by_key(|card| std::cmp::Reverse(card.sequence));
    Ok(cards)
}

#[cfg(test)]
#[path = "legacy_tests.rs"]
mod tests;
