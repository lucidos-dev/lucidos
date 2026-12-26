-- Supports follow-up candidate scans and settlement probes by input event ID.
CREATE INDEX IF NOT EXISTS idx_events_thread_type_input_event_id
    ON events (thread_id, event_type, (payload->>'input_event_id'))
    WHERE thread_id IS NOT NULL AND (payload->>'input_event_id') IS NOT NULL;
