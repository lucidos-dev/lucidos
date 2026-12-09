-- Supports MAX(sequence) in committed_event_horizon without scanning events.
-- Non-unique because the schema does not enforce sequence uniqueness.
CREATE INDEX IF NOT EXISTS idx_events_sequence
    ON events (sequence);
