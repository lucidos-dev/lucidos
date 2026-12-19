CREATE TABLE parked_hook_starts (
    thread_id UUID PRIMARY KEY,
    card_id UUID NOT NULL,
    starter_id UUID NOT NULL UNIQUE,
    start JSONB NOT NULL,
    starter_recorded BOOLEAN NOT NULL DEFAULT FALSE
);

DROP TABLE pending_event_hook_inputs;
