-- Routed spawn admission asks whether a thread id was already queued. Without
-- this index each probe walked every ThreadQueued row, which outlasted the
-- engine hop timeout on mature workspaces. The expression must match
-- HAS_SPAWN_RECORD_SQL and RESERVE_SPAWN_EXISTS_SQL in
-- api_shared/workspace_operations.rs, or the planner cannot use it.
CREATE INDEX IF NOT EXISTS idx_events_thread_queued_thread_id
    ON events (((payload->'data')->>'thread_id'))
    WHERE event_type = 'ThreadQueued'
      AND ((payload->'data')->>'thread_id') IS NOT NULL;
