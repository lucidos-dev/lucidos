CREATE TABLE thread_turn_states (
    thread_id uuid PRIMARY KEY,
    branch text,
    branch_sequence bigint,
    lifecycle_sequence bigint,
    lifecycle_running boolean,
    restore_request_sequence bigint,
    chat_start timestamptz,
    chat_activity timestamptz,
    chat_terminal timestamptz,
    fire_id uuid,
    fire_sequence bigint,
    terminal_id uuid,
    terminal_sequence bigint,
    terminal_created timestamptz,
    tool_created timestamptz
);

CREATE INDEX idx_thread_turn_states_terminal_created
    ON thread_turn_states (terminal_created) WHERE fire_id IS NOT NULL;

CREATE TABLE open_tool_calls (
    event_id uuid PRIMARY KEY,
    thread_id uuid NOT NULL,
    name text NOT NULL,
    created timestamptz NOT NULL,
    sequence bigint NOT NULL
);

CREATE INDEX idx_open_tool_calls_thread_order
    ON open_tool_calls (thread_id, created, sequence);
