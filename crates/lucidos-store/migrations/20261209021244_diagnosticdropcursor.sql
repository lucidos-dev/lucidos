CREATE TABLE diagnostic_drop_cursor (
    recipient_fingerprint text PRIMARY KEY CHECK (recipient_fingerprint <> ''),
    position bigint NOT NULL CHECK (position >= 0)
);
