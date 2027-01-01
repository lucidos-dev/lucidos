-- A thread delete finds every record it owns by these keys, and without them
-- each lookup walks a whole event type. The expressions must match
-- `family_event_predicate` and `LINKED_EVENT_PREDICATE` in
-- lucidos-api-threads/src/api/threads/delete.rs, or the planner cannot use them.
CREATE INDEX IF NOT EXISTS idx_events_system_owner_thread
    ON events (((payload->'data')->>'thread_id'))
    WHERE aggregate <> 'thread' AND aggregate <> 'domain'
      AND ((payload->'data')->>'thread_id') IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_events_sub_thread_card_source
    ON events ((payload#>>'{data,source_thread_id}'))
    WHERE aggregate = 'sub_thread_card';

CREATE INDEX IF NOT EXISTS idx_events_sub_thread_card_child
    ON events ((payload#>>'{data,child_thread_id}'))
    WHERE aggregate = 'sub_thread_card';

CREATE INDEX IF NOT EXISTS idx_events_notification_event
    ON events (((payload->'data')->>'event_id'))
    WHERE event_type = 'NotificationCreated'
      AND ((payload->'data')->>'event_id') IS NOT NULL;
