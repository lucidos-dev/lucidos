-- A retirement also has to work on a workspace missing the successor's seed.
-- Restore those rows without replacing routes or settings on existing ones.
INSERT INTO models (id, label, routes, sort_order, source, vision, default_effort) VALUES
  ('gemini-4-neon', 'Gemini 4 Neon',
   '[{"provider":"github-copilot","context_window":1048576},
     {"provider":"vertex","context_window":1048576}]'::jsonb,
   26, 'builtin', TRUE, 'high'),
  ('gemini-3.8-flash', 'Gemini 3.8 Flash',
   '[{"provider":"github-copilot","context_window":1048576},
     {"provider":"vertex","context_window":1048576},
     {"provider":"openrouter","id":"google/gemini-3.8-flash","context_window":1048576}]'::jsonb,
   31, 'builtin', TRUE, 'medium'),
  ('grok-4.6', 'Grok 4.6',
   '[{"provider":"github-copilot","context_window":500000},
     {"provider":"xai","context_window":500000}]'::jsonb,
   55, 'builtin', FALSE, 'high'),
  ('gpt-6.2-sol', 'GPT-6.2 Sol',
   '[{"provider":"chatgpt-plan","context_window":1050000},
     {"provider":"github-copilot","context_window":1050000},
     {"provider":"openai","context_window":1050000},
     {"provider":"openrouter","id":"openai/gpt-6.2-sol","context_window":1050000}]'::jsonb,
   35, 'builtin', TRUE, NULL),
  ('gpt-6.3-astra', 'GPT-6.3 Astra',
   '[{"provider":"chatgpt-plan","context_window":1050000},
     {"provider":"openai","context_window":1050000},
     {"provider":"openrouter","id":"openai/gpt-6.3-astra","context_window":1050000}]'::jsonb,
   33, 'builtin', TRUE, NULL)
ON CONFLICT (id) DO NOTHING;

-- As for the other GPT models, try the dedicated plan, then Copilot,
-- then the metered APIs. Keep any existing preferred-provider pin.
UPDATE models
SET routes = jsonb_insert(
        routes,
        ARRAY[CASE WHEN routes -> 0 ->> 'provider' = 'chatgpt-plan' THEN '1' ELSE '0' END],
        '{"provider":"github-copilot","context_window":1050000}'::jsonb
    ),
    updated_at = NOW()
WHERE id = 'gpt-6.3-astra'
  AND source = 'builtin'
  AND NOT routes @> '[{"provider":"github-copilot"}]'::jsonb;

CREATE OR REPLACE FUNCTION is_coding_agent_setting(key TEXT) RETURNS BOOLEAN
LANGUAGE sql IMMUTABLE AS $$
  SELECT key IN (
    'model_claude_code', 'model_codex', 'model_pi', 'model_copilot',
    'intelligence_ladder_claude_code', 'intelligence_ladder_codex',
    'intelligence_ladder_pi', 'intelligence_ladder_copilot'
  )
$$;

-- Move older references directly to the current successors, not via a
-- model this migration also retires. Existing coding-agent pins are untouched.
SELECT retire_model('gemini-3.1-pro-preview', 'gemini-4-neon', ARRAY['low', 'medium', 'high', 'xhigh']);
SELECT retire_model('gemini-3.1-flash-lite', 'gemini-3.8-flash', ARRAY['low', 'medium', 'high']);
SELECT retire_model('grok-4.20', 'grok-4.6', ARRAY['none', 'low', 'medium', 'high']);
SELECT retire_model('gpt-6.1-sol', 'gpt-6.2-sol', ARRAY['low', 'medium', 'high']);
SELECT retire_model('gpt-5.6-sol', 'gpt-6.2-sol', ARRAY['low', 'medium', 'high']);
SELECT retire_model('gpt-5.6-terra', 'gpt-6.2-sol', ARRAY['low', 'medium', 'high']);
SELECT retire_model('gpt-5.5', 'gpt-6.2-sol', ARRAY['low', 'medium', 'high']);
SELECT retire_model('gpt-5.4', 'gpt-6.2-sol', ARRAY['low', 'medium', 'high']);
SELECT retire_model('gpt-6-astra', 'gpt-6.3-astra', ARRAY['low', 'medium', 'high']);
SELECT retire_model('gpt-5.5-pro', 'gpt-6.3-astra', ARRAY['low', 'medium', 'high']);
-- Retire legacy rows that pre-ladder migrations disabled without a successor.
SELECT retire_model('gpt-5.3-codex', 'gpt-6.2-sol', ARRAY['low', 'medium', 'high']);
SELECT retire_model('gpt-5.3-codex-spark', 'gpt-6.2-sol', ARRAY['low', 'medium', 'high']);
SELECT retire_model('gpt-5.2-codex', 'gpt-6.2-sol', ARRAY['low', 'medium', 'high']);
SELECT retire_model('grok-4.5', 'grok-4.6', ARRAY['none', 'low', 'medium', 'high']);
SELECT retire_model('grok-4.3', 'grok-4.6', ARRAY['none', 'low', 'medium', 'high']);

-- Canonicalize saved Copilot SDK wire IDs (like `claude-sonnet-5.5`) to their
-- Lucidos model IDs (`claude-sonnet-5-5`) so saved settings match the catalog.
WITH copilot_wire_ids AS (
  SELECT DISTINCT m.id AS canonical_id, r.elem ->> 'id' AS wire_id
  FROM models m,
       LATERAL jsonb_array_elements(m.routes) AS r(elem)
  WHERE m.source = 'builtin'
    AND r.elem ->> 'provider' = 'github-copilot'
    AND r.elem ->> 'id' IS NOT NULL
    AND r.elem ->> 'id' <> m.id
)
UPDATE preferences p
   SET value = w.canonical_id,
       updated_at = NOW()
  FROM copilot_wire_ids w
 WHERE p.key = 'model_copilot'
   AND btrim(p.value, E' \t\n\r\f\v') = w.wire_id;

WITH copilot_wire_ids AS (
  SELECT DISTINCT m.id AS canonical_id, r.elem ->> 'id' AS wire_id
  FROM models m,
       LATERAL jsonb_array_elements(m.routes) AS r(elem)
  WHERE m.source = 'builtin'
    AND r.elem ->> 'provider' = 'github-copilot'
    AND r.elem ->> 'id' IS NOT NULL
    AND r.elem ->> 'id' <> m.id
), normalized AS (
  SELECT p.ctid AS row_ctid,
         (
           WITH items AS (
             SELECT n, item,
                    strpos(item, '=') > 0 AS has_eq,
                    btrim(split_part(item, '=', 1), E' \t\n\r\f\v') AS model_id,
                    CASE WHEN strpos(item, '=') > 0
                         THEN btrim(substr(item, strpos(item, '=') + 1), E' \t\n\r\f\v')
                         ELSE ''
                    END AS effort
               FROM regexp_split_to_table(p.value, ',') WITH ORDINALITY AS pairs (item, n)
           ), moved AS (
             SELECT i.n,
                    (i.has_eq AND w.canonical_id IS NOT NULL) AS rewritten,
                    CASE WHEN i.has_eq AND w.canonical_id IS NOT NULL
                         THEN substring(i.item FROM '^\s*') || w.canonical_id || '=' || i.effort
                         ELSE i.item
                    END AS item,
                    CASE WHEN i.has_eq
                         THEN COALESCE(w.canonical_id, i.model_id) || '=' || i.effort
                         ELSE btrim(i.item, E' \t\n\r\f\v')
                    END AS rung
               FROM items i
               LEFT JOIN copilot_wire_ids w ON i.has_eq AND w.wire_id = i.model_id
           )
           SELECT ltrim(string_agg(m.item, ',' ORDER BY m.n), E' \t\n\r\f\v')
             FROM moved m
            WHERE NOT (m.rewritten AND EXISTS (
                    SELECT 1 FROM moved other
                     WHERE other.rung = m.rung
                       AND (NOT other.rewritten OR other.n < m.n)))
         ) AS value
    FROM preferences p
   WHERE p.key = 'intelligence_ladder_copilot'
)
UPDATE preferences p
   SET value = n.value,
       updated_at = NOW()
  FROM normalized n
 WHERE p.ctid = n.row_ctid
   AND n.value IS NOT NULL
   AND n.value IS DISTINCT FROM p.value;
