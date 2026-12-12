INSERT INTO events (id, event_type, payload, created, aggregate, aggregate_id, thread_id)
SELECT gen_random_uuid(), 'HookStartParked',
       jsonb_build_object('starter_id', p.starter_id, 'starter', p.start->'starter'),
       q.created - INTERVAL '1 microsecond', 'thread', p.thread_id::text, p.thread_id
FROM parked_hook_starts p
JOIN LATERAL (
    SELECT created FROM events
    WHERE thread_id = p.thread_id
      AND event_type = 'UserQuestionAsked'
      AND payload->'hook_input'->>'starter_id' = p.starter_id::text
    ORDER BY sequence
    LIMIT 1
) q ON true
WHERE NOT p.starter_recorded;
