ALTER TABLE thread_summaries ADD COLUMN open_cards jsonb NOT NULL DEFAULT '[]'::jsonb
    CONSTRAINT thread_summaries_open_cards_array CHECK (jsonb_typeof(open_cards) = 'array');

-- Store only the fields card readers need, not the full event or tool input.
CREATE FUNCTION open_card_summary(card_type text, card_sequence bigint, body jsonb)
RETURNS jsonb LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT jsonb_build_object(
        'sequence', card_sequence,
        'id', COALESCE(body->>(CASE WHEN card_type = 'UserQuestionAsked' THEN 'tool_use_id' ELSE 'request_id' END), ''),
        'kind', CASE
            WHEN card_type <> 'UserQuestionAsked' THEN 'permission_prompt'
            WHEN body ? 'hook_input' THEN 'hook_input'
            WHEN body->'permission_request' ? 'prepared' THEN 'prepared_request'
            WHEN body ? 'permission_request' THEN 'engine_request'
            ELSE 'agent_question'
        END,
        'prompt_type', CASE WHEN card_type <> 'UserQuestionAsked' THEN card_type END,
        'payload', COALESCE((SELECT jsonb_object_agg(key, value)
            FROM jsonb_each(CASE WHEN jsonb_typeof(body) = 'object' THEN body ELSE '{}'::jsonb END)
            WHERE key = ANY(CASE WHEN card_type = 'UserQuestionAsked'
                THEN ARRAY['tool_use_id', 'question', 'options', 'multi_select', 'permission_request']
                ELSE ARRAY['request_id', 'auto_resolved', 'summary', 'tool_name', 'grant_offer',
                           'command', 'server_id', 'server_name', 'arguments_summary']
                END)), '{}'::jsonb));
$$;

-- INVARIANT: ADR 0803. Questions close by answer or agent progression.
-- Engine requests and hook inputs close only by answer.
WITH lanes(requested, resolved) AS (VALUES
    ('CodingAgentPermissionRequest', 'CodingAgentPermissionResolved'),
    ('CommandPermissionRequested', 'CommandPermissionResolved'),
    ('McpPermissionRequested', 'McpPermissionResolved')
), resolutions AS MATERIALIZED (
    SELECT l.requested, r.request_id
    FROM lanes l CROSS JOIN LATERAL (
        SELECT payload->>'request_id' AS request_id FROM events WHERE event_type = l.resolved
        OFFSET 0
    ) r
), cards AS (
    SELECT c.thread_id, c.sequence, open_card_summary(c.event_type, c.sequence, c.payload) AS card
    FROM events c
    WHERE c.event_type = 'UserQuestionAsked' AND c.thread_id IS NOT NULL
      AND CASE WHEN EXISTS (
          SELECT 1 FROM events a
          WHERE a.thread_id = c.thread_id AND a.event_type = 'UserQuestionAnswered'
            AND a.payload->>'tool_use_id' = c.payload->>'tool_use_id' AND a.sequence > c.sequence
      ) THEN FALSE
      WHEN c.payload ? 'hook_input' OR (c.payload ? 'permission_request' AND NOT c.payload->'permission_request' ? 'prepared') THEN TRUE
      ELSE NOT EXISTS (
          SELECT 1 FROM events later WHERE later.thread_id = c.thread_id AND later.sequence > c.sequence
            AND (later.event_type IN ('ResponseAborted', 'ResponseCanceled', 'ResponseFailed', 'CodingAgentIdled',
                  'CodingAgentTextStreamed', 'CodingAgentToolCalled', 'CodingAgentPromptSent', 'TextStreamed',
                  'ThoughtStreamed', 'ToolCalled', 'ToolResult', 'ResponseGenerated', 'SessionEnded')
                 OR (later.event_type = 'CodingAgentToolResult' AND later.payload->>'tool_use_id' = c.payload->>'tool_use_id'))
      ) END
    UNION ALL
    SELECT c.thread_id, c.sequence, open_card_summary(c.event_type, c.sequence, c.payload)
    FROM lanes l JOIN events c ON c.event_type = l.requested
    WHERE c.thread_id IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM resolutions r WHERE r.requested = c.event_type
          AND r.request_id = c.payload->>'request_id'
    )
), grouped AS (
    SELECT thread_id, jsonb_agg(card ORDER BY sequence) AS open_cards
    FROM cards GROUP BY thread_id
)
UPDATE thread_summaries s SET open_cards = g.open_cards
FROM grouped g WHERE s.thread_id = g.thread_id;
