use super::*;

pub(super) fn summary(emoji: &str, side: ReactionSide, text: &str) -> String {
    let subject = match side {
        ReactionSide::Message => "the message",
        ReactionSide::Reply => "your reply",
    };
    let excerpt: String = text
        .chars()
        .take(120)
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    format!("The user reacted {emoji} to {subject}: '{excerpt}'")
}

impl EventBus {
    pub async fn with_reaction_context(
        &self,
        thread: Uuid,
        input: Uuid,
        text: String,
    ) -> Result<String, Error> {
        let rows: Vec<(Uuid, serde_json::Value, Option<String>, bool)> = sqlx::query_as(
            "WITH receipts AS (
               SELECT payload->>'input_event_id' AS input, jsonb_array_elements_text(payload->'reaction_event_ids') AS reaction
               FROM events WHERE thread_id=$1 AND event_type='ReactionContextAttached'
             ) SELECT a.id, a.payload, quoted.payload->>'text', r.input IS NOT NULL
               FROM events a LEFT JOIN receipts r ON r.reaction=a.id::text
               LEFT JOIN events quoted ON quoted.thread_id=$1 AND quoted.id=(CASE a.payload->'target'->>'side'
                 WHEN 'message' THEN a.payload->'target'->>'turn_event_id' ELSE a.payload->>'reply_event_id' END)::uuid
              WHERE a.thread_id=$1 AND a.event_type='ReactionAdded' AND a.payload->'reactor'->>'type'='human'
                AND (r.input=$2 OR (r.input IS NULL AND NOT EXISTS (SELECT FROM receipts WHERE input=$2)
                  AND (a.payload->>'wakes'='false' OR EXISTS (SELECT FROM events f WHERE f.thread_id=$1
                    AND f.event_type='ReactionWakeFolded' AND f.payload->>'reaction_event_id'=a.id::text))
                  AND NOT EXISTS (SELECT FROM events d WHERE d.thread_id=$1 AND d.event_type='ReactionRemoved'
                    AND d.payload->'reaction_event_ids' ? a.id::text))) ORDER BY a.sequence")
            .bind(thread).bind(input.to_string()).fetch_all(self.pool()).await?;
        if rows.is_empty() {
            return Ok(text);
        }
        let replay = rows[0].3;
        let mut ids = Vec::new();
        let mut lines = Vec::new();
        let mut reactions = Vec::new();
        for (id, payload, quoted, _) in rows {
            let ThreadEvent::ReactionAdded { target, emoji, .. } =
                ThreadEvent::from_stored("ReactionAdded", payload)?
            else {
                return Err("Invalid reaction history".into());
            };
            reactions.push((id, target, emoji, quoted));
        }
        let replies: Vec<_> = reactions
            .iter()
            .filter(|(_, target, _, quoted)| target.side == ReactionSide::Reply && quoted.is_none())
            .map(|(_, target, ..)| target.turn_event_id)
            .collect();
        let transcript = if replies.is_empty() {
            Transcript::default()
        } else {
            Transcript::load(&mut *self.pool().acquire().await?, thread, &replies).await?
        };
        for (id, target, emoji, quoted) in reactions {
            let excerpt = match (target.side, &quoted) {
                (ReactionSide::Message, text) => text.as_deref().unwrap_or_default(),
                (ReactionSide::Reply, Some(text)) => text.trim_start(),
                (ReactionSide::Reply, None) => {
                    transcript.reply(target.turn_event_id).unwrap_or_default()
                }
            };
            ids.push(id);
            lines.push(summary(&emoji, target.side, excerpt));
        }
        if !replay {
            self.emit(BusEvent::Thread {
                thread_id: thread,
                event: ThreadEvent::ReactionContextAttached {
                    input_event_id: input,
                    reaction_event_ids: ids,
                },
                meta: EventMeta {
                    event_id: Some(Uuid::new_v5(&input, b"reaction-context")),
                    ..EventMeta::NONE
                },
            })
            .await?;
        }
        Ok(format!("{}\n\n{text}", lines.join("\n")))
    }
}
