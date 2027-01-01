-- Accept every tap kind the engine writes. An Undo config change tap names its
-- event by uuid. A judge-gate tap carries nothing: the client looks up a card
-- still waiting on the command judge when the owner taps.
ALTER TABLE notifications DROP CONSTRAINT notifications_tap_valid;
ALTER TABLE notifications ADD CONSTRAINT notifications_tap_valid
    CHECK (
        tap ? 'kind' AND (
            tap->>'kind' IN ('modal', 'navigate', 'judge-gate')
            OR (
                tap->>'kind' = 'restore-snapshot'
                AND jsonb_typeof(tap->'workspace_id') = 'string'
                AND length(tap->>'workspace_id') > 0
                AND jsonb_typeof(tap->'handle') = 'string'
                AND tap->>'handle' ~ '^snap_[0-7][0123456789ABCDEFGHJKMNPQRSTVWXYZ]{25}$'
            ) IS TRUE
            OR (
                tap->>'kind' = 'undo-config-change'
                AND jsonb_typeof(tap->'event_id') = 'string'
                AND tap->>'event_id' ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
            ) IS TRUE
        )
    );
