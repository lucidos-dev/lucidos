use crate::core::EventRow;

pub const CONSUMED_PREDICATE: &str = "e.thread_id = candidate.thread_id AND ( \
    (e.event_type = 'PromptInjected' AND e.payload->>'injected_message_id' = candidate.id::text) \
 OR (e.event_type = 'ChatTurnSettingsResolved' AND e.payload->>'request_event_id' = candidate.id::text) \
 OR (e.event_type IN ('UserQuestionAnswered', 'UserOnlyMessagePosted', 'CodingAgentCommandReceived') AND e.id = candidate.id))";

pub const HELD_MESSAGE_SQL: &str =
    "candidate.event_type = 'MessageReceived' AND candidate.payload @> '{\"queued_for_permission\":true}'";

pub fn is_permission_held(event: &EventRow) -> bool {
    event.event_type == "MessageReceived"
        && event.payload["queued_for_permission"].as_bool() == Some(true)
}

pub fn model_delivery_join() -> String {
    format!(
        "LEFT JOIN LATERAL (
             SELECT e.sequence, e.created FROM events e
             WHERE ({HELD_MESSAGE_SQL})
               AND ({CONSUMED_PREDICATE} OR (
                   e.thread_id = candidate.thread_id AND e.event_type = 'CodingAgentInputRead'
                   AND e.payload->>'input_event_id' = candidate.id::text))
               AND e.sequence > candidate.sequence
               AND NOT EXISTS (
                   SELECT 1 FROM events removed
                   WHERE removed.thread_id = candidate.thread_id
                     AND removed.event_type = 'QueuedMessageRemoved'
                     AND removed.payload->>'removed_message_id' = candidate.id::text)
             ORDER BY e.sequence LIMIT 1
         ) delivery ON TRUE"
    )
}

pub fn model_event_visible() -> String {
    format!("(NOT ({HELD_MESSAGE_SQL}) OR delivery.sequence IS NOT NULL)")
}
