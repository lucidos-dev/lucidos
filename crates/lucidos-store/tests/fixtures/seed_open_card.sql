WITH posted AS (
    INSERT INTO events (id, aggregate, aggregate_id, event_type, payload, thread_id)
    VALUES (gen_random_uuid(), 'thread', $1::uuid::text, $2, $3, $1)
    RETURNING event_type, sequence, payload
)
UPDATE thread_summaries
SET open_cards = open_cards || jsonb_build_array(open_card_summary(event_type, sequence, payload))
FROM posted WHERE thread_id = $1
