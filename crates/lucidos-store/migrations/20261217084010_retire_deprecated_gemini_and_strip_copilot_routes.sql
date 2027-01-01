-- Restore missing successors before retiring their predecessors. Existing rows
-- keep their route order, preferred provider and other settings.
INSERT INTO models (id, label, routes, vision, default_effort, sort_order, source) VALUES
  ('gemini-4-hydrogen', 'Gemini 4 Hydrogen',
   '[{"provider":"github-copilot","context_window":1048576},
     {"provider":"vertex","context_window":1048576},
     {"provider":"openrouter","id":"google/gemini-4-hydrogen","context_window":1048576}]'::jsonb,
   TRUE, 'high', 29, 'builtin'),
  ('gemini-4-carbon', 'Gemini 4 Carbon',
   '[{"provider":"github-copilot","context_window":1048576},
     {"provider":"vertex","context_window":1048576}]'::jsonb,
   TRUE, 'medium', 27, 'builtin')
ON CONFLICT (id) DO NOTHING;

-- Use the common effort tiers of each successor's routes. Move older
-- references directly to Hydrogen, including any saved after prior retirements.
-- Neither end may be a user model: a user's id is not the builtin named here.
SELECT retire_model('gemini-3.5-flash', 'gemini-4-hydrogen', ARRAY['low', 'medium', 'high'])
WHERE NOT EXISTS (SELECT 1 FROM models
                  WHERE id IN ('gemini-3.5-flash', 'gemini-4-hydrogen') AND source = 'user');
SELECT retire_model('gemini-3-flash-preview', 'gemini-4-hydrogen', ARRAY['low', 'medium', 'high'])
WHERE NOT EXISTS (SELECT 1 FROM models
                  WHERE id IN ('gemini-3-flash-preview', 'gemini-4-hydrogen') AND source = 'user');
SELECT retire_model('gemini-3.1-flash-lite', 'gemini-4-hydrogen', ARRAY['low', 'medium', 'high'])
WHERE NOT EXISTS (SELECT 1 FROM models
                  WHERE id IN ('gemini-3.1-flash-lite', 'gemini-4-hydrogen') AND source = 'user');
SELECT retire_model('gemini-3.8-flash', 'gemini-4-hydrogen', ARRAY['low', 'medium', 'high'])
WHERE NOT EXISTS (SELECT 1 FROM models
                  WHERE id IN ('gemini-3.8-flash', 'gemini-4-hydrogen') AND source = 'user');
SELECT retire_model('gemini-4-argon', 'gemini-4-carbon', ARRAY['low', 'medium', 'high'])
WHERE NOT EXISTS (SELECT 1 FROM models
                  WHERE id IN ('gemini-4-argon', 'gemini-4-carbon') AND source = 'user');

-- Preserve the remaining route order and declared context windows for old pins.
-- A row a workspace edited down to Copilot alone keeps that route. Restoring
-- the native route would reopen a provider the user removed. Copilot answers
-- the withdrawn model with a typed error instead.
UPDATE models m
SET routes = (
      SELECT jsonb_agg(route ORDER BY position)
      FROM jsonb_array_elements(m.routes) WITH ORDINALITY AS entries(route, position)
      WHERE route ->> 'provider' <> 'github-copilot'
    ),
    preferred_provider = NULLIF(m.preferred_provider, 'github-copilot'),
    updated_at = NOW()
WHERE m.id IN ('grok-4.6', 'gemini-3.8-flash', 'gemini-4-argon')
  AND m.source = 'builtin'
  AND m.routes @> '[{"provider":"github-copilot"}]'::jsonb
  AND EXISTS (
        SELECT 1 FROM jsonb_array_elements(m.routes) AS other(route)
        WHERE other.route ->> 'provider' <> 'github-copilot'
      );
