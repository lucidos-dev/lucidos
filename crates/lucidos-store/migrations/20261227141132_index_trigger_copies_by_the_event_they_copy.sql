-- A trigger's queue record holds a copy of the event that fired it. A thread
-- delete finds those copies by these keys (`LINKED_EVENT_PREDICATE` and
-- `family_event_predicate` in lucidos-api-threads/src/api/threads/delete.rs).
CREATE INDEX IF NOT EXISTS idx_events_trigger_copy_source
    ON events ((payload->'data'->'request'->>'source_event_id'))
    WHERE event_type = 'ThreadQueued'
      AND (payload->'data'->'request'->>'source_event_id') IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_events_trigger_copy_origin
    ON events ((payload->'data'->'request'->>'origin_thread_id'))
    WHERE event_type = 'ThreadQueued'
      AND (payload->'data'->'request'->>'source_event_id') IS NULL;
