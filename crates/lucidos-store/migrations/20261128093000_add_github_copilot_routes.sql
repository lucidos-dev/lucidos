-- Route every registered builtin model that GitHub Copilot serves to
-- `github-copilot` ahead of pay-per-token APIs and after dedicated plans
-- (ADR 0836).
--
-- Wire IDs match pinned pi 1.7.0's `github-copilot` model catalog: Claude
-- models use dots (`claude-opus-5.5`) while Lucidos model IDs use hyphens
-- (`claude-opus-5-5`). Context windows match the model's existing primary
-- route so models without a declared window keep falling back to the prefix map.
--
-- User rows are left alone. A re-run is a no-op for rows that already route
-- to `github-copilot`.

WITH copilot_models(id, wire_id) AS (
    VALUES
        ('claude-fable-5-2',  'claude-fable-5.2'),
        ('claude-fable-5-1',  'claude-fable-5.1'),
        ('claude-fable-5',    'claude-fable-5'),
        ('claude-opus-5-5',   'claude-opus-5.5'),
        ('claude-sonnet-5-5', 'claude-sonnet-5.5'),
        ('claude-sonnet-5',   'claude-sonnet-5'),
        ('claude-haiku-5-5',  'claude-haiku-5.5'),
        ('claude-opus-4-8',   'claude-opus-4.8'),
        ('claude-sonnet-4-6', 'claude-sonnet-4.6'),
        ('claude-haiku-4-5',  'claude-haiku-4.5'),
        ('gemini-3.8-flash',  'gemini-3.8-flash'),
        ('gemini-4-argon',    'gemini-4-argon'),
        ('gemini-4-carbon',   'gemini-4-carbon'),
        ('gemini-4-neon',     'gemini-4-neon'),
        ('gpt-5.3-codex',     'gpt-5.3-codex'),
        ('gpt-5.6-luna',      'gpt-5.6-luna'),
        ('gpt-5.6-sol',       'gpt-5.6-sol'),
        ('gpt-6-astra',       'gpt-6-astra'),
        ('gpt-6-luna',        'gpt-6-luna'),
        ('gpt-6.1-sol',       'gpt-6.1-sol'),
        ('gpt-6.2-astra',     'gpt-6.2-astra'),
        ('gpt-6.2-sol',       'gpt-6.2-sol'),
        ('grok-4.5',          'grok-4.5'),
        ('grok-4.6',          'grok-4.6')
)
UPDATE models m
SET routes = (
    SELECT jsonb_agg(r.elem ORDER BY r.tier, r.ord)
    FROM (
        SELECT
            t.elem,
            CASE
                WHEN t.elem ->> 'provider' = 'chatgpt-plan' THEN 0
                ELSE 2
            END AS tier,
            t.ord
        FROM jsonb_array_elements(m.routes) WITH ORDINALITY AS t(elem, ord)
        UNION ALL
        SELECT
            jsonb_strip_nulls(
                jsonb_build_object(
                    'provider', 'github-copilot',
                    'id', CASE WHEN cm.wire_id = m.id THEN NULL ELSE cm.wire_id END,
                    'context_window', (m.routes -> 0 -> 'context_window')
                )
            ) AS elem,
            1 AS tier,
            0 AS ord
    ) AS r
)
FROM copilot_models cm
WHERE m.id = cm.id
  AND m.source = 'builtin'
  AND NOT m.routes @> '[{"provider": "github-copilot"}]'::jsonb;
