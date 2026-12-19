-- Compact search projection for message text, plus entity and draft indexes.
--
-- Serving thread text search off `events` forces Postgres to read thousands
-- of scattered heap and TOAST pages across a multi-GB table. `thread_messages`
-- holds only searchable message rows, kept in sync by triggers on `events`.
--
-- Also indexes `memory_entries.entities` via an immutable text helper so the
-- entity arm filters `memory_entries` before joining `thread_messages`, and
-- indexes non-empty `thread_summaries` drafts.
CREATE EXTENSION IF NOT EXISTS pg_trgm;

CREATE TABLE IF NOT EXISTS thread_messages (
    event_id UUID PRIMARY KEY,
    thread_id UUID NOT NULL,
    created TIMESTAMPTZ NOT NULL,
    content TEXT NOT NULL
);

CREATE OR REPLACE FUNCTION sync_thread_messages() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        DELETE FROM thread_messages WHERE event_id = OLD.id;
        RETURN OLD;
    END IF;

    IF NEW.event_type IN ('MessageReceived', 'ResponseGenerated')
       AND NEW.thread_id IS NOT NULL THEN
        INSERT INTO thread_messages (event_id, thread_id, created, content)
        VALUES (
            NEW.id,
            NEW.thread_id,
            NEW.created,
            COALESCE(NEW.payload->>'text', '') || ' ' || COALESCE(NEW.payload->>'content', '')
        )
        ON CONFLICT (event_id) DO UPDATE SET
            thread_id = EXCLUDED.thread_id,
            created = EXCLUDED.created,
            content = EXCLUDED.content;
    ELSIF TG_OP = 'UPDATE' THEN
        DELETE FROM thread_messages WHERE event_id = OLD.id;
    END IF;
    RETURN NEW;
END;
$$;

-- Install triggers before the backfill so `SHARE ROW EXCLUSIVE` blocks
-- concurrent `events` writers until this migration transaction commits.
DROP TRIGGER IF EXISTS trg_events_sync_thread_messages_insert ON events;
CREATE TRIGGER trg_events_sync_thread_messages_insert
    AFTER INSERT ON events
    FOR EACH ROW
    WHEN (NEW.event_type IN ('MessageReceived', 'ResponseGenerated') AND NEW.thread_id IS NOT NULL)
    EXECUTE FUNCTION sync_thread_messages();

DROP TRIGGER IF EXISTS trg_events_sync_thread_messages_update ON events;
CREATE TRIGGER trg_events_sync_thread_messages_update
    AFTER UPDATE OF event_type, thread_id, created, payload ON events
    FOR EACH ROW
    WHEN (
        (OLD.event_type IN ('MessageReceived', 'ResponseGenerated') AND OLD.thread_id IS NOT NULL)
        OR (NEW.event_type IN ('MessageReceived', 'ResponseGenerated') AND NEW.thread_id IS NOT NULL)
    )
    EXECUTE FUNCTION sync_thread_messages();

DROP TRIGGER IF EXISTS trg_events_sync_thread_messages_delete ON events;
CREATE TRIGGER trg_events_sync_thread_messages_delete
    AFTER DELETE ON events
    FOR EACH ROW
    WHEN (OLD.event_type IN ('MessageReceived', 'ResponseGenerated') AND OLD.thread_id IS NOT NULL)
    EXECUTE FUNCTION sync_thread_messages();

INSERT INTO thread_messages (event_id, thread_id, created, content)
SELECT id,
       thread_id,
       created,
       COALESCE(payload->>'text', '') || ' ' || COALESCE(payload->>'content', '')
FROM events
WHERE event_type IN ('MessageReceived', 'ResponseGenerated')
  AND thread_id IS NOT NULL
ON CONFLICT (event_id) DO NOTHING;

CREATE INDEX IF NOT EXISTS idx_thread_messages_content_trgm
    ON thread_messages USING gin (content gin_trgm_ops);

CREATE INDEX IF NOT EXISTS idx_thread_messages_thread_id
    ON thread_messages (thread_id);

-- Keep `idx_events_message_thread`: `recent_thread_messages_for_extraction`
-- still reads `events` by thread and message type.
DROP INDEX IF EXISTS idx_events_message_text_trgm;

CREATE OR REPLACE FUNCTION jsonb_array_to_search_text(arr jsonb) RETURNS text
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT CASE
        WHEN jsonb_typeof(arr) = 'array' THEN
            COALESCE((SELECT string_agg(elem, E'\n') FROM jsonb_array_elements_text(arr) AS elem), '')
        ELSE ''
    END
$$;

DO $$
BEGIN
    IF to_regclass('public.memory_entries') IS NOT NULL THEN
        EXECUTE 'CREATE INDEX IF NOT EXISTS memory_entries_entities_trgm_idx
                 ON memory_entries USING gin (jsonb_array_to_search_text(entities) gin_trgm_ops)';
    END IF;
END;
$$;

CREATE INDEX IF NOT EXISTS idx_thread_summaries_compose_nonempty
    ON thread_summaries (thread_id)
    WHERE compose_text <> '';
