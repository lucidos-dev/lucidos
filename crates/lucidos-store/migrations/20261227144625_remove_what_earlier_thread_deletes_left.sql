-- Removes what a thread delete left behind before it covered every record
-- (ADR 0192). Only ids that a `ThreadsDeleted` record lists are touched, and
-- none that a thread uses again. The matches mirror `family_event_predicate`
-- and `LINKED_EVENT_PREDICATE` in
-- lucidos-api-threads/src/api/threads/delete.rs.
--
-- INVARIANT: Every cast from text is guarded. A migration that fails keeps the
-- engine from starting.
DO $$
DECLARE
    uuid_shape CONSTANT text :=
        '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$';
    gone_ids uuid[];
    gone_texts text[];
    doomed uuid[];
    newest uuid[];
BEGIN
    SELECT array_agg(listed.id) INTO gone_ids
    FROM (
        SELECT DISTINCT CASE WHEN item.value ~ uuid_shape THEN item.value::uuid END AS id
        FROM events record
        CROSS JOIN LATERAL jsonb_array_elements_text(
            CASE WHEN jsonb_typeof(record.payload->'data'->'thread_ids') = 'array'
                 THEN record.payload->'data'->'thread_ids'
                 ELSE '[]'::jsonb END
        ) AS item(value)
        WHERE record.event_type = 'ThreadsDeleted' AND record.aggregate = 'ops'
    ) listed
    WHERE listed.id IS NOT NULL
      AND NOT EXISTS (SELECT 1 FROM thread_summaries t WHERE t.thread_id = listed.id)
      AND NOT EXISTS (SELECT 1 FROM events e WHERE e.thread_id = listed.id);

    IF gone_ids IS NULL THEN
        RETURN;
    END IF;
    gone_texts := gone_ids::text[];

    -- The records a deleted thread owns, and its trigger copies with no source.
    SELECT array_agg(e.id) INTO doomed
    FROM events e
    WHERE (e.aggregate = 'review' AND e.aggregate_id = ANY(gone_texts))
       OR (e.aggregate = 'sub_thread_card' AND e.aggregate_id = ANY(gone_texts))
       OR (e.aggregate = 'sub_thread_card'
           AND e.payload#>>'{data,source_thread_id}' = ANY(gone_texts))
       OR (e.aggregate = 'sub_thread_card'
           AND e.payload#>>'{data,child_thread_id}' = ANY(gone_texts))
       OR (e.aggregate <> 'thread' AND e.aggregate <> 'domain'
           AND e.payload->'data'->>'thread_id' = ANY(gone_texts))
       OR (e.event_type = 'ThreadQueued' AND e.aggregate = 'thread_queue'
           AND e.payload->'data'->'request'->>'source_event_id' IS NULL
           AND e.payload->'data'->'request'->>'origin_thread_id' = ANY(gone_texts));

    -- The trigger copies whose source event is gone. The copied payload may
    -- name the deleted thread in any `thread_id` field, at any depth.
    WITH copies AS MATERIALIZED (
        SELECT e.id,
               e.payload->'data'->'request' AS request,
               e.payload->'data'->'request'->>'source_event_id' AS source
        FROM events e
        WHERE e.event_type = 'ThreadQueued' AND e.aggregate = 'thread_queue'
          AND e.payload->'data'->'request'->>'source_event_id' IS NOT NULL
    ), orphans AS MATERIALIZED (
        SELECT c.id, c.request
        FROM copies c
        LEFT JOIN events s
          ON s.id = CASE WHEN c.source ~ uuid_shape THEN c.source::uuid END
        WHERE s.id IS NULL
    )
    SELECT array_cat(doomed, array_agg(o.id)) INTO doomed
    FROM orphans o
    WHERE o.request->>'origin_thread_id' = ANY(gone_texts)
       OR EXISTS (
           SELECT 1
           FROM jsonb_path_query(
               o.request->'event_payload',
               'strict $.** ? (@.type() == "object").keyvalue()'
           ) AS field(pair)
           WHERE field.pair->>'key' LIKE '%thread\_id'
             AND field.pair->>'value' = ANY(gone_texts)
       );

    -- What exists only because of a removed row, until a pass finds nothing new.
    newest := doomed;
    WHILE cardinality(newest) > 0 LOOP
        SELECT array_agg(e.id) INTO newest
        FROM events e
        WHERE ((e.event_type = 'NotificationCreated'
                AND e.payload->'data'->>'event_id' = ANY(newest::text[]))
            OR (e.event_type = 'ThreadQueued'
                AND e.payload->'data'->'request'->>'source_event_id' = ANY(newest::text[])))
          AND e.aggregate <> 'domain'
          AND e.id <> ALL(doomed);
        doomed := array_cat(doomed, newest);
    END LOOP;

    DELETE FROM notifications WHERE thread_id = ANY(gone_ids) OR event_id = ANY(doomed);

    -- INVARIANT: No statement runs on `events` when nothing is doomed. Even an
    -- empty DELETE advances `event_history_generation`.
    IF doomed IS NULL THEN
        RETURN;
    END IF;

    DELETE FROM thread_queue q
    USING events e
    WHERE e.id = ANY(doomed)
      AND e.event_type = 'ThreadQueued'
      AND q.id = CASE WHEN e.aggregate_id ~ uuid_shape THEN e.aggregate_id::uuid END;

    DELETE FROM events WHERE id = ANY(doomed);
END
$$;
