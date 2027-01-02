-- Supports MAX(sequence) WHERE event_type = 'DiagnosticBundleSent' in
-- diagnostic snapshots and internal fault queries without scanning
-- idx_events_sequence backwards across all events.
CREATE INDEX IF NOT EXISTS idx_events_diagnostic_bundle_sent_seq
    ON events (sequence)
    WHERE event_type = 'DiagnosticBundleSent';
